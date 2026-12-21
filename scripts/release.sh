#!/usr/bin/env bash
set -e

cd "$(git rev-parse --show-toplevel)"
version=$(cargo pkgid --offline --locked -p ksef)
version=${version##*#}
version=${version##*@}

cargo build --release --locked --bin ksef
gh release create "v$version" target/release/ksef.exe --notes ""
