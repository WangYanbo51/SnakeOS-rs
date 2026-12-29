"""Provision the fixed SnakeOS Live account database without argv secrets."""
import argparse
import getpass
import hashlib
from pathlib import Path
import secrets
import warnings


def validate(data):
    if len(data) != 104 or data[:8] != b"SNAKEAC1" or data[8:24] == data[56:72]:
        raise ValueError("invalid account database")
    for i in (8, 56):
        if not any(data[i:i+16]) or not any(data[i+16:i+48]):
            raise ValueError("empty account record")
    return data


def build(root, guest):
    if root == guest:
        raise ValueError("use different root and guest passwords")
    data = b"SNAKEAC1"
    for password in (root, guest):
        if not 15 <= len(password) <= 64 or not all(32 <= c <= 126 for c in password):
            raise ValueError("expected 15 to 64 printable ASCII characters")
        salt = secrets.token_bytes(16)
        data += salt + hashlib.pbkdf2_hmac("sha256", password, salt, 600_000)
    return validate(data)


def prompt(user):
    password = getpass.getpass(f"{user} password (15-64 printable ASCII): ")
    if password != getpass.getpass("Confirm: "):
        raise ValueError("passwords do not match")
    return password.encode("ascii")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    warnings.simplefilter("error", getpass.GetPassWarning)
    try:
        data = build(prompt("root"), prompt("guest"))
        args.output.parent.mkdir(parents=True, exist_ok=True)
        with args.output.open("xb") as out:
            out.write(data)
    except (ValueError, OSError, getpass.GetPassWarning) as exc:
        parser.error(str(exc))
