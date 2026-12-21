#!/usr/bin/env bash
set -e

cd "$(git rev-parse --show-toplevel)"
version=$(cargo pkgid --offline --locked -p ksef)
version=${version##*#}
version=${version##*@}

git tag "v$version"
git push origin "v$version"
