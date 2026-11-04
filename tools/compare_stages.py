"""Compare two composed stages value by value (e.g. the same export written as USDA and USDC).

usage: python compare_stages.py <a/world.usda> <b/world.usda>

Checks that both stages have the same prim paths, types, properties, attribute values and
relationship targets. Exit code 1 on any difference.
"""
import sys

from pxr import Sdf, Usd


def props(prim):
    out = {}
    for p in prim.GetProperties():
        if isinstance(p, Usd.Attribute):
            v = p.Get()
            # Asset values carry a resolved absolute path, which differs between two output
            # folders; compare the authored path instead.
            if isinstance(v, Sdf.AssetPath):
                v = v.path
            out[p.GetName()] = ("attr", str(p.GetTypeName()), v)
        else:
            out[p.GetName()] = ("rel", [str(t) for t in p.GetTargets()])
    return out


def main():
    a, b = Usd.Stage.Open(sys.argv[1]), Usd.Stage.Open(sys.argv[2])
    pa = {str(p.GetPath()): p for p in a.Traverse()}
    pb = {str(p.GetPath()): p for p in b.Traverse()}
    diffs = []
    for k in sorted(set(pa) ^ set(pb)):
        diffs.append(f"prim only in one stage: {k}")
    values = 0
    for k in sorted(set(pa) & set(pb)):
        x, y = pa[k], pb[k]
        if x.GetTypeName() != y.GetTypeName():
            diffs.append(f"{k}: type {x.GetTypeName()} vs {y.GetTypeName()}")
        px, py = props(x), props(y)
        for n in sorted(set(px) | set(py)):
            values += 1
            if px.get(n) != py.get(n):
                diffs.append(f"{k}.{n} differs")
    print(f"prims: {len(pa)} vs {len(pb)}, properties compared: {values}, differences: {len(diffs)}")
    for d in diffs[:20]:
        print("  ", d)
    print("RESULT:", "IDENTICAL" if not diffs else "DIFFERENT")
    sys.exit(1 if diffs else 0)


if __name__ == "__main__":
    main()
