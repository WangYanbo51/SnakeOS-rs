"""Shared paths for the SnakeOS QEMU launcher."""
import os
import sys


ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.join(ROOT, "tools"))

LOADER_EFI = os.path.join(ROOT, "build", "target", "x86_64-unknown-uefi", "release", "snake-loader.efi")
KERNEL_ELF = os.path.join(ROOT, "build", "target", "x86_64-unknown-none", "release", "snake-kernel")
OVMF_DIR = os.path.join(ROOT, ".tools", "ovmf", "edk2-stable202611-r1-bin", "x64")
DEFAULT_QEMU = os.path.join(ROOT, ".tools", "qemu", "mingw64", "bin", "qemu-system-x86_64.exe")
BUILD = os.path.join(ROOT, "build")
MON_PORT = 45555
