#!/usr/bin/env python3
"""Read the running Orion application's own accessibility tree.

The point of this script is simple. Starting the application proves it
does not crash. It does not prove the *frontend* was loaded — a webview
that failed to reach the dev server still leaves a running process and
an empty window.

The webview's contents are exposed through the platform's own
accessibility API, exactly like any other application's. So the question
"did the real frontend load?" has a real answer: read the tree and look
for the text that only the frontend has.

Usage:

    python3 scripts/read-app-tree.py <expected-text> [<expected-text> ...]

Exits 0 when every expected string was found, 1 otherwise.
"""

import sys

try:
    import pyatspi
except ImportError:  # pragma: no cover - depends on the host
    print("pyatspi is not available", file=sys.stderr)
    sys.exit(2)


def walk(node, depth=0, out=None):
    """Collect the names and roles of every node under `node`."""
    if out is None:
        out = []
    try:
        name = node.name
        role = node.getRoleName()
    except Exception:
        return out
    out.append((depth, role, name))
    try:
        children = list(node)
    except Exception:
        children = []
    for child in children:
        walk(child, depth + 1, out)
    return out


def main() -> int:
    expected = sys.argv[1:]
    if not expected:
        print("no expected text given", file=sys.stderr)
        return 2

    desktop = pyatspi.Registry.getDesktop(0)
    apps = [app for app in desktop if app is not None]

    orion = None
    for app in apps:
        try:
            if app.name == "Orion" or "orion" in (app.name or "").lower():
                orion = app
                break
        except Exception:
            continue

    if orion is None:
        print("the running applications are:", file=sys.stderr)
        for app in apps:
            try:
                print(f"  - {app.name}", file=sys.stderr)
            except Exception:
                pass
        print("Orion was not found on the accessibility bus", file=sys.stderr)
        return 1

    nodes = walk(orion)
    haystack = "\n".join(f"{role} {name}" for _, role, name in nodes)

    print(f"read {len(nodes)} nodes from the running application")
    for _, role, name in nodes[:40]:
        if name:
            print(f"    {role}: {name}")

    missing = [text for text in expected if text.lower() not in haystack.lower()]
    if missing:
        print("NOT FOUND:", ", ".join(missing), file=sys.stderr)
        return 1

    print("found:", ", ".join(expected))
    return 0


if __name__ == "__main__":
    sys.exit(main())
