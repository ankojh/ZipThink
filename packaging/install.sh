#!/bin/sh
# Installs this unpacked release beside any others under PREFIX, and switches
# PREFIX/current to it. Configuration and data are never touched.
#
#   ./install.sh PREFIX                 install and switch
#   ./install.sh PREFIX --stage         install without switching
#   ./install.sh PREFIX --switch NAME   switch to an installed release
#
# Stop `zipthink serve` and take a backup before switching.
set -eu

usage() {
  echo "usage: install.sh PREFIX [--stage | --switch NAME]" >&2
  exit 2
}

# The link is replaced in one step: it names the old release or the new one.
switch() {
  [ -x "$prefix/releases/$1/bin/zipthink" ] || {
    echo "no such installed release: $1" >&2
    exit 1
  }
  ln -sfn "releases/$1" "$prefix/.current.next"
  mv -Tf "$prefix/.current.next" "$prefix/current"
  echo "current: $1"
}

[ $# -ge 1 ] || usage
mkdir -p "$1"
prefix=$(cd "$1" && pwd)
shift
if [ "${1-}" = --switch ]; then
  [ $# -eq 2 ] || usage
  switch "$2"
  exit 0
fi
stage=
if [ "${1-}" = --stage ]; then
  stage=yes
  shift
fi
[ $# -eq 0 ] || usage

cd "$(dirname "$0")"
sha256sum --check --quiet --strict SHA256SUMS || {
  echo "this copy of the release is damaged; nothing was installed" >&2
  exit 1
}
name=$(basename "$(pwd)")
if [ -e "$prefix/releases/$name" ]; then
  echo "already installed: $name"
else
  mkdir -p "$prefix/releases"
  partial="$prefix/releases/.$name.partial"
  rm -rf "$partial"
  cp -R . "$partial"
  mv -T "$partial" "$prefix/releases/$name"
  echo "installed: $name"
fi
[ -n "$stage" ] || switch "$name"
