#!/usr/bin/env python3
"""Package Duerer release archives (duerer + viewer + runtime deps + tools + licenses + manifest).

Usage:
    python scripts/package_release.py [--target <triple>] [--target-dir <dir>] [--out-dir dist]
                                      [--bundle-runtime | --no-bundle-runtime] [--verify]
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

WINDOWS_SYSTEM_DLLS = {
    "advapi32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "cfgmgr32.dll",
    "combase.dll",
    "comctl32.dll",
    "comdlg32.dll",
    "crypt32.dll",
    "d2d1.dll",
    "d3d11.dll",
    "d3d12.dll",
    "dbghelp.dll",
    "dcomp.dll",
    "dwmapi.dll",
    "dwrite.dll",
    "dxgi.dll",
    "gdi32.dll",
    "glu32.dll",
    "imm32.dll",
    "iphlpapi.dll",
    "kernel32.dll",
    "msvcp140.dll",
    "msvcp140_1.dll",
    "msvcrt.dll",
    "ncrypt.dll",
    "netapi32.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "opengl32.dll",
    "powrprof.dll",
    "propsys.dll",
    "psapi.dll",
    "rpcrt4.dll",
    "sechost.dll",
    "secur32.dll",
    "setupapi.dll",
    "shcore.dll",
    "shell32.dll",
    "shlwapi.dll",
    "synchronization.dll",
    "ucrtbase.dll",
    "user32.dll",
    "userenv.dll",
    "uxtheme.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "version.dll",
    "vulkan-1.dll",
    "winhttp.dll",
    "wininet.dll",
    "winmm.dll",
    "wintrust.dll",
    "ws2_32.dll",
}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def read_workspace_version() -> str:
    cargo_toml = REPO_ROOT / "Cargo.toml"
    text = cargo_toml.read_text(encoding="utf-8")
    m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
    if m:
        return m.group(1)
    viewer_toml = REPO_ROOT / "viewer" / "Cargo.toml"
    m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', viewer_toml.read_text(encoding="utf-8"))
    return m.group(1) if m else "0.0.0"


def detect_platform_arch(target_triple: str | None) -> tuple[str, str]:
    if target_triple:
        parts = target_triple.split("-")
        arch = parts[0] if parts else platform.machine().lower()
        low = target_triple.lower()
        if "windows" in low:
            plat = "windows"
        elif "apple" in low or "darwin" in low:
            plat = "macos"
        elif "linux" in low:
            plat = "linux"
        else:
            plat = sys.platform
        return plat, arch

    sys_map = {"win32": "windows", "darwin": "macos", "linux": "linux"}
    plat = sys_map.get(sys.platform, platform.system().lower())
    mach = platform.machine().lower()
    arch_map = {"amd64": "x86_64", "x86_64": "x86_64", "arm64": "aarch64", "aarch64": "aarch64"}
    arch = arch_map.get(mach, mach)
    return plat, arch


def find_binary(name: str, plat: str, target_triple: str | None, target_dir: Path | None, profile: str) -> Path:
    exe = f"{name}.exe" if plat == "windows" else name
    roots: list[Path] = []
    if target_dir:
        roots.append(target_dir)
    else:
        roots.extend([
            REPO_ROOT / "target",
            REPO_ROOT / ("target-core" if name == "duerer" else "target-viewer"),
            REPO_ROOT / "target-viewer",
            REPO_ROOT / "target-core",
        ])

    candidates: list[Path] = []
    for r in roots:
        if target_triple:
            candidates.append(r / target_triple / profile / exe)
        candidates.append(r / profile / exe)

    for c in candidates:
        if c.is_file():
            return c
    raise FileNotFoundError(f"Could not find {exe} in: {', '.join(str(c) for c in candidates)}")


def parse_pe_imports(path: Path) -> list[str]:
    """Parse PE32/PE32+ import and delay-import DLL names without external tools."""
    data = path.read_bytes()
    if len(data) < 0x40 or data[:2] != b"MZ":
        return []
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_off + 24 > len(data) or data[pe_off : pe_off + 4] != b"PE\x00\x00":
        return []
    _, num_sections, _, _, _, opt_size, _ = struct.unpack_from("<HHIIIHH", data, pe_off + 4)
    opt_off = pe_off + 24
    if opt_off + opt_size > len(data) or opt_size < 2:
        return []
    magic = struct.unpack_from("<H", data, opt_off)[0]
    if magic == 0x20B:  # PE32+
        dd_off = opt_off + 112
    elif magic == 0x10B:  # PE32
        dd_off = opt_off + 96
    else:
        return []

    sec_off = opt_off + opt_size
    sections: list[tuple[int, int, int, int]] = []
    for i in range(num_sections):
        off = sec_off + i * 40
        if off + 40 > len(data):
            break
        vsize, vaddr, raw_size, raw_ptr = struct.unpack_from("<IIII", data, off + 8)
        sections.append((vaddr, max(vsize, raw_size), raw_ptr, raw_size))

    def rva_to_off(rva: int) -> int | None:
        for vaddr, span, raw_ptr, raw_size in sections:
            if vaddr <= rva < vaddr + span:
                rel = rva - vaddr
                if rel < raw_size and raw_ptr + rel < len(data):
                    return raw_ptr + rel
        return None

    def read_cstr(off: int) -> str:
        end = data.find(b"\x00", off)
        if end < 0:
            end = len(data)
        return data[off:end].decode("ascii", errors="replace")

    dlls: list[str] = []
    # DataDirectory[1] = Import Table
    if dd_off + 16 <= opt_off + opt_size:
        imp_rva, _ = struct.unpack_from("<II", data, dd_off + 8)
        if imp_rva:
            off = rva_to_off(imp_rva)
            while off is not None and off + 20 <= len(data):
                oft, ts, fwd, name_rva, ft = struct.unpack_from("<IIIII", data, off)
                if (oft | ts | fwd | name_rva | ft) == 0:
                    break
                noff = rva_to_off(name_rva)
                if noff is not None:
                    dlls.append(read_cstr(noff))
                off += 20

    # DataDirectory[13] = Delay Import Descriptor
    if dd_off + 14 * 8 <= opt_off + opt_size:
        dimp_rva, _ = struct.unpack_from("<II", data, dd_off + 13 * 8)
        if dimp_rva:
            off = rva_to_off(dimp_rva)
            while off is not None and off + 32 <= len(data):
                attrs, name_rva = struct.unpack_from("<II", data, off)
                if attrs == 0 and name_rva == 0:
                    break
                noff = rva_to_off(name_rva)
                if noff is not None:
                    dlls.append(read_cstr(noff))
                off += 32

    seen: set[str] = set()
    unique: list[str] = []
    for d in dlls:
        low = d.lower()
        if low not in seen:
            seen.add(low)
            unique.append(d)
    return unique


def is_windows_system_dll(name: str, resolved: Path | None) -> bool:
    low = name.lower()
    if low in WINDOWS_SYSTEM_DLLS or low.startswith(("api-ms-win-", "ext-ms-win-")):
        return True
    if resolved is not None:
        win_dir = Path(os.environ.get("SystemRoot", r"C:\Windows")).resolve()
        try:
            resolved.resolve().relative_to(win_dir)
            return True
        except ValueError:
            pass
    return False


def resolve_windows_dll(name: str, search_dirs: list[Path]) -> Path | None:
    for d in search_dirs:
        cand = d / name
        if cand.is_file():
            return cand
    for raw in os.environ.get("PATH", "").split(os.pathsep):
        if not raw:
            continue
        cand = Path(raw) / name
        if cand.is_file():
            return cand
    return None


def inspect_and_bundle_runtime(
    binary: Path, plat: str, bundle_dest: Path, bundle_runtime: bool
) -> tuple[list[str], list[str]]:
    """Inspect shared-library dependencies and optionally copy non-system libs next to `binary`."""
    deps: list[str] = []
    bundled: list[str] = []

    if plat == "windows":
        deps = parse_pe_imports(binary)
        if bundle_runtime:
            search_dirs = [binary.parent, binary.parent / "deps"]
            queue = list(deps)
            visited: set[str] = set()
            while queue:
                dll = queue.pop(0)
                low = dll.lower()
                if low in visited:
                    continue
                visited.add(low)
                resolved = resolve_windows_dll(dll, search_dirs)
                if is_windows_system_dll(dll, resolved):
                    continue
                if resolved is not None:
                    dst = bundle_dest / resolved.name
                    if not dst.exists():
                        shutil.copy2(resolved, dst)
                        bundled.append(resolved.name)
                    for sub_dll in parse_pe_imports(resolved):
                        if sub_dll.lower() not in visited:
                            queue.append(sub_dll)
    elif plat == "linux":
        proc = subprocess.run(["ldd", str(binary)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if proc.returncode == 0:
            for line in proc.stdout.splitlines():
                line = line.strip()
                if "=>" in line:
                    left, right = line.split("=>", 1)
                    lib_name = left.strip()
                    path_part = right.strip().split(" (", 1)[0].strip()
                    deps.append(lib_name)
                    if bundle_runtime and path_part and Path(path_part).is_file():
                        p = Path(path_part)
                        if not str(p).startswith(("/lib/", "/lib64/", "/usr/lib/")):
                            dst = bundle_dest / p.name
                            if not dst.exists():
                                shutil.copy2(p, dst)
                                bundled.append(p.name)
                elif line and not line.startswith("linux-vdso"):
                    deps.append(line.split(" ", 1)[0])
    elif plat == "macos":
        proc = subprocess.run(["otool", "-L", str(binary)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if proc.returncode == 0:
            for line in proc.stdout.splitlines()[1:]:
                lib = line.strip().split(" (", 1)[0].strip()
                if not lib:
                    continue
                deps.append(lib)
                if bundle_runtime and not lib.startswith(("/System/Library/", "/usr/lib/", "@executable_path/")):
                    p = Path(lib)
                    if p.is_file():
                        dst = bundle_dest / p.name
                        if not dst.exists():
                            shutil.copy2(p, dst)
                            bundled.append(p.name)
    return deps, bundled


def generate_third_party_licenses(out_path: Path) -> None:
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1"],
        cwd=str(REPO_ROOT),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    if proc.returncode != 0:
        raise RuntimeError(f"cargo metadata failed: {proc.stderr}")
    meta = json.loads(proc.stdout)
    pkgs = [p for p in meta.get("packages", []) if p.get("source") is not None]
    pkgs.sort(key=lambda p: (p["name"].lower(), p["version"]))

    lines = [
        "Duerer Third-Party Software Licenses",
        "====================================",
        "",
        f"Generated from `cargo metadata --format-version 1` ({len(pkgs)} third-party crates).",
        "",
    ]
    for p in pkgs:
        name = p["name"]
        version = p["version"]
        lic = p.get("license") or p.get("license_file") or "UNKNOWN"
        repo = p.get("repository") or p.get("homepage") or ""
        lines.append(f"- {name} {version} | License: {lic}" + (f" | {repo}" if repo else ""))
    lines.append("")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text("\n".join(lines), encoding="utf-8")


def copy_tools(dest_tools: Path) -> None:
    src_tools = REPO_ROOT / "tools"
    if not src_tools.is_dir():
        return
    shutil.copytree(
        src_tools,
        dest_tools,
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc", ".DS_Store"),
        dirs_exist_ok=True,
    )


def verify_archive(zip_path: Path, sha_path: Path, plat: str) -> None:
    expected_sha = sha_path.read_text(encoding="utf-8").strip().split()[0]
    actual_sha = sha256_file(zip_path)
    if expected_sha != actual_sha:
        raise RuntimeError(f"Archive SHA-256 mismatch: expected {expected_sha}, got {actual_sha}")

    with tempfile.TemporaryDirectory(prefix="duerer_verify_") as tmp:
        tmp_dir = Path(tmp)
        with zipfile.ZipFile(zip_path, "r") as zf:
            zf.extractall(tmp_dir)

        manifest = json.loads((tmp_dir / "manifest.json").read_text(encoding="utf-8"))
        for entry in manifest["files"]:
            fp = tmp_dir / entry["path"]
            if not fp.is_file():
                raise RuntimeError(f"Missing packaged file from manifest: {entry['path']}")
            if sha256_file(fp) != entry["sha256"]:
                raise RuntimeError(f"SHA-256 mismatch for {entry['path']}")

        exe = ".exe" if plat == "windows" else ""
        for name in ("duerer", "viewer"):
            bin_path = tmp_dir / "bin" / f"{name}{exe}"
            if not bin_path.is_file():
                raise RuntimeError(f"Missing binary in archive: {bin_path}")
            if plat != "windows":
                bin_path.chmod(bin_path.stat().st_mode | 0o755)
            res = subprocess.run(
                [str(bin_path), "--version"],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=30,
            )
            if res.returncode != 0:
                raise RuntimeError(f"{bin_path} --version failed ({res.returncode}): {res.stderr}")
            print(f"verified {name}: {res.stdout.strip()}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Package Duerer release archive")
    parser.add_argument("--target", default=None, help="Rust target triple (e.g. x86_64-pc-windows-msvc)")
    parser.add_argument("--target-dir", type=Path, default=None, help="Cargo target directory override")
    parser.add_argument("--profile", default="release", choices=["release", "debug"])
    parser.add_argument("--out-dir", type=Path, default=REPO_ROOT / "dist")
    parser.add_argument("--version", default=None)
    parser.add_argument("--bundle-runtime", dest="bundle_runtime", action="store_true", default=None)
    parser.add_argument("--no-bundle-runtime", dest="bundle_runtime", action="store_false")
    parser.add_argument("--verify", action="store_true", help="Unzip and smoke-test duerer --version and viewer --version")
    args = parser.parse_args()

    plat, arch = detect_platform_arch(args.target)
    version = args.version or read_workspace_version()
    bundle_runtime = (plat == "windows") if args.bundle_runtime is None else args.bundle_runtime

    duerer_bin = find_binary("duerer", plat, args.target, args.target_dir, args.profile)
    viewer_bin = find_binary("viewer", plat, args.target, args.target_dir, args.profile)

    archive_stem = f"Duerer-{plat}-{arch}"
    args.out_dir.mkdir(parents=True, exist_ok=True)
    zip_path = args.out_dir / f"{archive_stem}.zip"
    sha_path = args.out_dir / f"{archive_stem}.zip.sha256"

    with tempfile.TemporaryDirectory(prefix="duerer_pkg_") as stage_tmp:
        stage = Path(stage_tmp)
        bin_dir = stage / "bin"
        bin_dir.mkdir(parents=True, exist_ok=True)

        binaries_meta = []
        for bin_src in (duerer_bin, viewer_bin):
            bin_dst = bin_dir / bin_src.name
            shutil.copy2(bin_src, bin_dst)
            deps, bundled = inspect_and_bundle_runtime(bin_src, plat, bin_dir, bundle_runtime)
            binaries_meta.append({
                "name": bin_src.stem,
                "path": f"bin/{bin_src.name}",
                "dependencies": deps,
                "bundled_runtime_libs": bundled,
            })

        copy_tools(stage / "tools")
        for doc in ("LICENSE", "README.md", "CHANGELOG.md"):
            src_doc = REPO_ROOT / doc
            if src_doc.is_file():
                shutil.copy2(src_doc, stage / doc)

        generate_third_party_licenses(stage / "ThirdParty" / "THIRD_PARTY_LICENSES.txt")

        file_entries = []
        for p in sorted(stage.rglob("*")):
            if p.is_file():
                rel = p.relative_to(stage).as_posix()
                file_entries.append({
                    "path": rel,
                    "size": p.stat().st_size,
                    "sha256": sha256_file(p),
                })

        manifest = {
            "name": "Duerer",
            "version": version,
            "platform": plat,
            "arch": arch,
            "bundle_runtime": bundle_runtime,
            "binaries": binaries_meta,
            "files": file_entries,
        }
        (stage / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

        with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
            for p in sorted(stage.rglob("*")):
                if p.is_file():
                    zf.write(p, p.relative_to(stage).as_posix())

    digest = sha256_file(zip_path)
    sha_path.write_text(f"{digest}  {zip_path.name}\n", encoding="utf-8")
    print(f"packaged {zip_path} ({zip_path.stat().st_size} bytes)")
    print(f"sha256:  {sha_path}")

    if args.verify:
        verify_archive(zip_path, sha_path, plat)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
