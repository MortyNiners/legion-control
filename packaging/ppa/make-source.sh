#!/usr/bin/env bash
# Makes the source package of a release for the PPA (Ubuntu), unsigned:
#
#   packaging/ppa/make-source.sh REPOSITORY TAG SERIES RELEASE OUTPUT_DIR [REVISION]
#   packaging/ppa/make-source.sh . v0.2.0-beta.4 resolute 26.04 target/ppa
#
# 1. legion-control_<version>.orig.tar.xz: the files of TAG and, in vendor/, the Rust crates of its
#    Cargo.lock (Launchpad builds without a network). Made once per version, then used again:
#    Launchpad refuses a second one with other bytes. Keep it.
# 2. The folder legion-control-<version> with debian/ (this folder's, with the changelog of TAG,
#    its last entry for SERIES). It must not exist yet. Sign and upload from there:
#      dpkg-buildpackage -S -sa -d -nc -k<key>      (-sd once the orig file is on Launchpad)
#      dput ppa:<owner>/legion-control ../legion-control_<version>_source.changes
#
# The PPA's version sorts before the release's own .deb of the same version, and after the version
# before it: 0.2.0~beta3-1 < 0.2.0~beta4-1~ppa1~ubuntu26.04 < 0.2.0~beta4-1.
#
# Needs: git, cargo (with a network), tar, xz, dpkg-dev.
set -euo pipefail
umask 022
if [[ $# != 5 && $# != 6 ]]; then
  sed -n '2,19s/^# \{0,1\}//p' "$0" >&2
  exit 2
fi
HERE=$(cd "$(dirname "$0")" && pwd)
REPOSITORY=$(cd "$1" && pwd)
TAG=$2
SERIES=$3
RELEASE=$4
REVISION=${6:-1}
mkdir -p "$5"
OUT=$(cd "$5" && pwd)

CHANGELOG=$(git -C "$REPOSITORY" show "$TAG:packaging/deb/changelog")
VERSION=$(sed -n '1s/^legion-control (\([^)]*\)) .*/\1/p' <<<"$CHANGELOG")
UPSTREAM=${VERSION%-*}
DATE=$(sed -n 's/^ -- .*>  \(.*\)$/\1/p' <<<"$CHANGELOG" | sed -n 1p)
if [[ -z $VERSION || -z $DATE ]]; then
  echo "make-source.sh: no changelog entry in $TAG" >&2
  exit 1
fi
EPOCH=$(date -d "$DATE" +%s)
NAME=legion-control-$UPSTREAM
ORIG=$OUT/legion-control_$UPSTREAM.orig.tar.xz
DIR=$OUT/$NAME
if [[ -e $DIR ]]; then
  echo "make-source.sh: $DIR exists; move it away first" >&2
  exit 1
fi

if [[ -e $ORIG ]]; then
  tar -C "$OUT" --warning=no-timestamp -xf "$ORIG"
else
  mkdir "$DIR"
  git -C "$REPOSITORY" archive "$TAG" | tar -x -C "$DIR"
  (cd "$DIR" && cargo vendor --locked --quiet vendor >/dev/null)
  tar -C "$OUT" --sort=name --mtime="@$EPOCH" --owner=0 --group=0 --numeric-owner \
    --format=gnu -c "$NAME" | xz -T0 -6 >"$ORIG.part"
  mv "$ORIG.part" "$ORIG"
fi
echo "==> $ORIG"

cp -r "$HERE/debian" "$DIR/debian"
cp "$DIR/packaging/deb/copyright" "$DIR/debian/copyright"
sed "1s/.*/legion-control ($VERSION~ppa$REVISION~ubuntu$RELEASE) $SERIES; urgency=medium/" \
  <<<"$CHANGELOG" >"$DIR/debian/changelog"
echo "==> $DIR ($(dpkg-parsechangelog -l "$DIR/debian/changelog" -S Version))"
