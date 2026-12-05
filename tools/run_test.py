#!/usr/bin/env python3
"""Run one test export into export/<version>_<YYYYMMDD-HHMM>_<desc>/ with run.log + verification.

Cross-platform Python replacement for tools/run_test.sh.

usage:
    python tools/run_test.py <desc> [--render] [--no-verify] [--expect x1,z1,x2,z2] -- <duerer export args (without --out)>
"""
from __future__ import annotations

import datetime
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
VER_DIR = HERE.parent


def _find_repo_root() -> Path:
    if (VER_DIR / "Cargo.toml").is_file():
        return VER_DIR
    return VER_DIR.parent


def _find_duerer_bin(root: Path) -> Path:
    exe = ".exe" if sys.platform == "win32" else ""
    env_bin = os.environ.get("DUERER_BIN")
    if env_bin and Path(env_bin).is_file():
        return Path(env_bin)
    candidates = [
        VER_DIR / "bin" / f"duerer{exe}",
        VER_DIR / f"duerer{exe}",
        root / "target" / "release" / f"duerer{exe}",
        root / "target-core" / "release" / f"duerer{exe}",
        root / "target" / "debug" / f"duerer{exe}",
        root / "target-core" / "debug" / f"duerer{exe}",
    ]
    for c in candidates:
        if c.is_file():
            return c
    which = shutil.which("duerer")
    if which:
        return Path(which)
    raise FileNotFoundError(f"Could not locate duerer{exe} binary; set DUERER_BIN or build with cargo build --release")


def _find_python(root: Path) -> str:
    venv_py = root / ".venv-usd" / ("Scripts/python.exe" if sys.platform == "win32" else "bin/python")
    if venv_py.is_file():
        return str(venv_py)
    return sys.executable


def _dir_size_human(path: Path) -> str:
    total = 0
    for root_dir, _, files in os.walk(path):
        for f in files:
            try:
                total += (Path(root_dir) / f).stat().st_size
            except OSError:
                pass
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if total < 1024 or unit == "TB":
            return f"{total:.1f} {unit}" if unit != "B" else f"{total} B"
        total /= 1024
    return f"{total:.1f} TB"


def _free_disk_human(path: Path) -> str:
    target = path
    while not target.exists() and target.parent != target:
        target = target.parent
    usage = shutil.disk_usage(target)
    gb = usage.free / (1024 ** 3)
    return f"{gb:.1f} GiB"


def _parse_args(argv: list[str]) -> tuple[str, bool, bool, list[str], list[str]]:
    if not argv or argv[0] in ("-h", "--help"):
        print(__doc__)
        sys.exit(0)
    desc = argv[0]
    i = 1
    render = False
    verify = True
    expect: list[str] = []
    while i < len(argv) and argv[i] != "--":
        arg = argv[i]
        if arg == "--render":
            render = True
        elif arg == "--no-verify":
            verify = False
        elif arg == "--expect":
            i += 1
            if i >= len(argv):
                raise SystemExit("--expect requires x1,z1,x2,z2")
            expect = [v.strip() for v in argv[i].split(",") if v.strip()]
        else:
            raise SystemExit(f"Unknown option before --: {arg}")
        i += 1
    if i < len(argv) and argv[i] == "--":
        i += 1
    export_args = argv[i:]
    return desc, render, verify, expect, export_args


def main() -> int:
    desc, render, verify, expect, export_args = _parse_args(sys.argv[1:])
    root = _find_repo_root()
    duerer_bin = _find_duerer_bin(root)
    py_exe = _find_python(root)
    version = VER_DIR.name

    export_base = Path(os.environ.get("DUERER_EXPORT_ROOT", str(root / "export")))
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M")
    run_dir = export_base / f"{version}_{stamp}_{desc}"
    stage_dir = run_dir / "stage"
    run_dir.mkdir(parents=True, exist_ok=True)
    log_path = run_dir / "run.log"

    cmd = [str(duerer_bin), "export", *export_args, "--out", str(stage_dir)]
    log_lines = [
        f"# Duerer test run {datetime.datetime.now().strftime('%Y-%m-%d %H:%M:%S')}",
        f"binary:  {duerer_bin} ({version})",
        f"free disk before: {_free_disk_human(export_base)}",
        f"command: {' '.join(cmd)}",
        "",
    ]

    t0 = time.perf_counter()
    proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8", errors="replace")
    elapsed = time.perf_counter() - t0
    (run_dir / "export_stdout.txt").write_text(proc.stdout, encoding="utf-8")
    (run_dir / "time.txt").write_text(f"wall_seconds: {elapsed:.3f}\n{proc.stderr}", encoding="utf-8")
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        sys.stdout.write(proc.stdout)
        return proc.returncode

    log_lines.append(proc.stdout.rstrip())
    log_lines.extend(["", "## timing", f"real_seconds: {elapsed:.3f}"])
    if proc.stderr.strip():
        log_lines.append(proc.stderr.strip())

    stats_path = stage_dir / "export_stats.json"
    if stats_path.is_file():
        log_lines.extend(["", "## export_stats.json (excerpt)"])
        stats = json.loads(stats_path.read_text(encoding="utf-8"))
        keys = [
            "threads",
            "chunks_requested",
            "chunks_loaded_incl_halo",
            "chunks_exported",
            "chunks_empty",
            "quads",
            "materials",
            "chunk_format",
            "layer_bytes",
            "texture_bytes",
            "y_range_emitted",
            "seconds",
            "chunks_per_second",
            "peak_rss_mb",
            "chunk_errors",
            "chunks_skipped_not_full",
        ]
        for k in keys:
            if k in stats:
                log_lines.append(f"{k}: {stats[k]}")
    log_lines.append(f"output size: {_dir_size_human(stage_dir)}")
    log_lines.extend(["", "## verify_usd.py"])

    vstatus = 0
    verify_file = run_dir / "verify.txt"
    if verify:
        vcmd = [py_exe, str(HERE / "verify_usd.py"), str(stage_dir / "world.usda"), *expect]
        vproc = subprocess.run(vcmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
        verify_file.write_text(vproc.stdout, encoding="utf-8")
        vstatus = vproc.returncode
    else:
        verify_file.write_text("skipped (--no-verify)\n", encoding="utf-8")
    log_lines.append(verify_file.read_text(encoding="utf-8").rstrip())

    if render:
        sys.path.insert(0, str(HERE))
        from blender_render import find_blender

        blender = find_blender()
        log_lines.extend(["", "## blender"])
        if blender:
            bcmd = [blender, "-b", "--factory-startup", "-P", str(HERE / "blender_render.py"), "--", str(stage_dir / "world.usda"), str(run_dir), "32", "1280"]
            bproc = subprocess.run(bcmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace")
            (run_dir / "blender_stdout.txt").write_text(bproc.stdout, encoding="utf-8")
            matches = [ln for ln in bproc.stdout.splitlines() if re.search(r"BLENDER_REPORT|Error|error", ln)]
            log_lines.extend(matches[:20])
            tail = [ln for ln in bproc.stdout.splitlines() if re.search(r"Time:|Saved:", ln)]
            log_lines.extend(tail[-4:])
        else:
            log_lines.append("Blender executable not found; skipped render.")

    log_lines.append(f"free disk after: {_free_disk_human(export_base)}")
    log_text = "\n".join(log_lines) + "\n"
    log_path.write_text(log_text, encoding="utf-8")

    print(run_dir)
    for ln in log_text.splitlines()[-25:]:
        print(ln)
    return vstatus


if __name__ == "__main__":
    raise SystemExit(main())
