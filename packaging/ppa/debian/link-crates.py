"""Links each crate of VENDOR as NAME-VERSION in TARGET, as cargo's registry names them, where
packaging/deb/third-party-licenses.py reads the crates' licences.

    python3 -I link-crates.py VENDOR TARGET
"""

import os
import sys
import tomllib

vendor, target = (os.path.abspath(p) for p in sys.argv[1:3])
for entry in sorted(os.listdir(vendor)):
    with open(os.path.join(vendor, entry, "Cargo.toml"), "rb") as file:
        package = tomllib.load(file)["package"]
    link = os.path.join(target, f"{package['name']}-{package['version']}")
    os.symlink(os.path.join(vendor, entry), link)
