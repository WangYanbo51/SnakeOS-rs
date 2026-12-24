"""RUSTC_WORKSPACE_WRAPPER shim for clippy on the pinned GNU toolchain.

The pinned GNU toolchain ships no clippy-driver, so clippy comes from the
MSVC-hosted toolchain. Cargo also wraps workspace build scripts with
RUSTC_WORKSPACE_WRAPPER; those compile for the GNU host, where the MSVC
clippy-driver would default to an MSVC target and fail without link.exe.
Forward build-script compilations to the real rustc and everything else to
clippy-driver.
"""

import os
import subprocess
import sys


def main() -> int:
    args = sys.argv[1:]
    if not args:
        print("clippy-wrapper: missing rustc path", file=sys.stderr)
        return 2
    is_build_script = any(
        args[i] == "--crate-name"
        and i + 1 < len(args)
        and args[i + 1] == "build_script_build"
        for i in range(len(args) - 1)
    )
    if is_build_script:
        cmd = args
    else:
        clippy = os.environ.get("SNAKE_CLIPPY_DRIVER")
        if not clippy:
            print("clippy-wrapper: SNAKE_CLIPPY_DRIVER not set", file=sys.stderr)
            return 2
        cmd = [clippy] + args
    return subprocess.call(cmd)


if __name__ == "__main__":
    sys.exit(main())
