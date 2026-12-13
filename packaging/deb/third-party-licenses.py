"""Writes the licences of the Rust crates linked into Legion Control's programs, for the Debian
package (build.sh): /usr/share/doc/legion-control/third-party-licenses.txt.gz.

    cargo tree -e normal,no-proc-macro --prefix none --format '{p}\t{l}\t{r}' ... |
        python3 -I third-party-licenses.py VERSION > third-party-licenses.txt

Reads the crates' sources where cargo keeps them ($CARGO_HOME/registry/src) and prints each
crate's licence files; a text that several crates share is printed once. Fails when a crate or
its licence files cannot be found, so that the package never ships without them.
"""

import glob
import hashlib
import os
import sys

LICENCE_FILES = ("licen", "copying", "unlicense", "notice", "copyright")


def crates(lines):
    """(name, version, licence, repository) of each crate from the registry, once, sorted."""
    found = {}
    for line in lines:
        line = line.rstrip("\n").removesuffix(" (*)")
        if not line.strip():
            continue
        package, licence, repository = (line.split("\t") + ["", ""])[:3]
        parts = package.split(" ")
        if len(parts) != 2:
            continue  # a crate of this workspace: "name vX (/path)"
        name, version = parts[0], parts[1].removeprefix("v")
        found[(name, version)] = (licence.strip(), repository.strip())
    return [(n, v, l, r) for (n, v), (l, r) in sorted(found.items())]


def source_dir(name, version):
    home = os.environ.get("CARGO_HOME") or os.path.expanduser("~/.cargo")
    dirs = sorted(glob.glob(os.path.join(home, "registry", "src", "*", f"{name}-{version}")))
    if not dirs:
        sys.exit(f"third-party-licenses: the source of {name} {version} is not in {home}")
    return dirs[0]


def licence_files(directory):
    names = [
        n
        for n in sorted(os.listdir(directory))
        if n.lower().startswith(LICENCE_FILES) and os.path.isfile(os.path.join(directory, n))
    ]
    if not names:
        sys.exit(f"third-party-licenses: no licence file in {directory}")
    return names


def main():
    version = sys.argv[1] if len(sys.argv) > 1 else ""
    listed = crates(sys.stdin)
    if not listed:
        sys.exit("third-party-licenses: no crates on the input")
    out = sys.stdout
    title = f"Rust crates in Legion Control {version}".rstrip()
    out.write(f"{title}\n{'=' * len(title)}\n\n")
    out.write(
        "The programs legion-control and legion-controld contain these Rust libraries (crates),\n"
        "linked in when they were built. Each is listed with the licence its authors declare,\n"
        "followed by the licence files it comes with. A text that several crates share is\n"
        "printed once; the others refer to it.\n\n"
    )
    for name, version_, licence, repository in listed:
        out.write(f"- {name} {version_}: {licence}")
        out.write(f" ({repository})\n" if repository else "\n")
    seen = {}
    for name, version_, _licence, _repository in listed:
        directory = source_dir(name, version_)
        for file in licence_files(directory):
            with open(os.path.join(directory, file), encoding="utf-8", errors="replace") as f:
                text = f.read().strip("\n")
            digest = hashlib.sha256(text.encode()).hexdigest()
            head = f"{name} {version_}: {file}"
            out.write(f"\n{'-' * 78}\n{head}\n{'-' * 78}\n")
            if digest in seen:
                out.write(f"The same text as {seen[digest]}.\n")
            else:
                seen[digest] = head
                out.write(text + "\n")


if __name__ == "__main__":
    main()
