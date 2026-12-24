"""Copy only the programs and disk images sent for this signing pass."""

from pathlib import Path
import shutil
import sys
import tarfile


def plan(bundle, outdir, members):
    # Destination names come from the local bundle. Each platform can return
    # a separate subset. The vendor copy of Node stays with the builder.
    files = {}
    directories = {"."}
    for path in bundle.rglob("*"):
        rel = path.relative_to(bundle)
        if len(rel.parts) < 2 or rel.parts[0] not in ("windows", "macos"):
            continue
        if not path.is_file():
            continue
        directories.update(parent.as_posix() for parent in rel.parents)
        if rel.as_posix() != "windows/node/node.exe":
            files[rel.as_posix()] = rel

    root = outdir.resolve(strict=True)
    outputs = []
    seen = set()
    for member in members:
        name = member.name
        if name.startswith("./"):
            name = name[2:] or "."
        if member.isdir() and name in directories:
            continue
        if member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE) or name not in files:
            raise ValueError("unexpected file or directory in signing output")
        target = root / files[name]
        target.parent.resolve().relative_to(root)
        if target in seen or target.exists():
            raise ValueError("duplicate file in signing output")
        seen.add(target)
        outputs.append((member, target))
    if not outputs:
        raise ValueError("no signed files returned")
    return outputs


def copy_signed(bundle, outdir, archive):
    with tarfile.open(archive, "r:*") as returned:
        # Check every entry before writing. Use the same parser for the bytes
        # and create only new regular files, without applying tar metadata.
        outputs = plan(bundle, outdir, returned.getmembers())
        for member, target in outputs:
            target.parent.mkdir(parents=True, exist_ok=True)
            with returned.extractfile(member) as source, target.open("xb") as dest:
                shutil.copyfileobj(source, dest)


if __name__ == "__main__":
    try:
        copy_signed(*(Path(arg) for arg in sys.argv[1:]))
    except (OSError, ValueError, tarfile.TarError) as exc:
        raise SystemExit("Cannot read signed files: " + str(exc)) from None
