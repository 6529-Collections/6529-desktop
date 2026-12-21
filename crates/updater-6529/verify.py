"""Check the complete exported library against the consumer's reviewed pin."""
import hashlib
import re
from pathlib import Path

FILES = ("Cargo.toml", "rustfmt.toml", "src/lib.rs", "src/appimage.rs",
         "tests/appimage.rs", "tests/runtime.rs", "LICENSE", "verify.py")
PIN = "SOURCE.sha256"
REVISION = "UPSTREAM"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def receipt(files):
    return "".join(f"{digest(files[name])}  {name}\n" for name in FILES).encode()


def layout(root, standalone):
    expected = set(FILES) | {PIN, REVISION}
    if standalone:
        expected.add("Cargo.lock")
    dirs = {"src", "tests"}
    if root.is_symlink() or root.resolve() != root.absolute():
        raise SystemExit("Use an ordinary directory for the shared updater")
    for folder in ("", *sorted(dirs)):
        directory = root / folder
        if not directory.exists():
            continue
        for path in directory.iterdir():
            name = path.relative_to(root).as_posix()
            if not path.is_symlink() and path.resolve() == path.absolute():
                if path.is_dir() and name in dirs | {"target"}:
                    continue
                if name in expected and path.is_file():
                    continue
            raise SystemExit(f"Unexpected updater input {name}")


def verify(root):
    standalone = (root.parent.parent / "src-tauri" / "Cargo.toml").is_file()
    layout(root, standalone)
    data = {name: (root / name).read_bytes() for name in FILES}
    pin = receipt(data)
    if (root / PIN).read_bytes() != pin:
        raise SystemExit("Updater contents differ from SOURCE.sha256")
    fields = (root / REVISION).read_text(encoding="ascii").splitlines()
    lock = digest((root / "Cargo.lock").read_bytes()) if standalone else "workspace"
    if (len(fields) != 3 or not re.fullmatch("[0-9a-f]{40}", fields[0])
            or fields[1:] != [digest(pin), lock]):
        raise SystemExit("Updater receipt or standalone lock differs from UPSTREAM")
    print(f"updater-6529 {fields[0]} {fields[1]}")


if __name__ == "__main__":
    verify(Path(__file__).absolute().parent)
