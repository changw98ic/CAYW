#!/bin/sh
# Assemble the four release programs for the build host. Does not publish or install.
set -eu
[ "${1:-}" = --help ] && { echo 'Usage: sh scripts/package-cli.sh OUTPUT_DIRECTORY'; exit 0; }
[ $# -eq 1 ] || { echo 'expected a new output directory' >&2; exit 1; }
# Fix the native target rather than silently honoring CARGO_BUILD_TARGET.
case "$(uname -s)/$(uname -m)" in
    Darwin/arm64) target=aarch64-apple-darwin ;;
    Linux/x86_64) target=x86_64-unknown-linux-gnu ;;
    *) echo 'packaging requires macOS arm64 or Linux x86_64' >&2; exit 1 ;;
esac
command -v python3 >/dev/null 2>&1 || { echo 'packaging requires python3 for third-party notices' >&2; exit 1; }
root=$(CDPATH= cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
[ -z "$(git status --porcelain)" ] || { echo "commit or stash source changes before packaging; BUILD.json binds a clean commit" >&2; exit 1; }
case $1 in /*) output=$1 ;; *) output=$root/$1 ;; esac
[ ! -e "$output" ] || { echo 'output already exists; refusing to replace it' >&2; exit 1; }
revision=$(git rev-parse HEAD)
# A shared explicit target directory also works for the independent client workspace.
case ${CARGO_TARGET_DIR:-target} in
    /*) target_dir=${CARGO_TARGET_DIR} ;;
    *) target_dir=$root/${CARGO_TARGET_DIR:-target} ;;
esac
parent=$(dirname "$output")
mkdir -p "$parent"
stage=$(mktemp -d "$parent/.cayw-package.XXXXXX")
trap 'rm -rf "$stage"' 0
mkdir "$stage/bin"
python3 -I scripts/generate-third-party-notices.py --root "$root" --target "$target" --output "$stage/THIRD-PARTY-NOTICES"
[ -s "$stage/THIRD-PARTY-NOTICES" ] || { echo 'third-party notices are empty' >&2; exit 1; }
version=$(cargo metadata --locked --offline --no-deps --format-version 1 | python3 -c '
import json
import sys

packages = json.load(sys.stdin)["packages"]
print(next(package["version"] for package in packages if package["name"] == "cayw-runtime"))
')
cargo build --release --locked --target "$target" --target-dir "$target_dir" -p cayw-runtime --bin cayw --no-default-features --features plugins
cargo build --release --locked --target "$target" --target-dir "$target_dir" -p cayw-tui --bin cayw-tui -p cayw-webui --bin cayw-webui
cargo build --release --locked --target "$target" --target-dir "$target_dir" --manifest-path examples/headless-client/Cargo.toml --bin cayw-client
for program in cayw cayw-client cayw-tui cayw-webui; do
    cp "$target_dir/$target/release/$program" "$stage/bin/$program"
done
set --
if [ "$target" = aarch64-apple-darwin ]; then
    cp scripts/install-cli.sh "$stage/install.sh"
    set -- install.sh
fi
cp LICENSE "$stage/LICENSE"
mkdir "$stage/third-party"
cp third-party/CDLA-Permissive-2.0.txt "$stage/third-party/CDLA-Permissive-2.0.txt"
cp third-party/pi-MIT.txt "$stage/third-party/pi-MIT.txt"
# Do not label binaries with a commit that changed while Cargo was running.
[ "$(git rev-parse HEAD)" = "$revision" ] && git diff --quiet HEAD -- || {
    echo 'tracked source changed during packaging; refusing to label this bundle' >&2
    exit 1
}
printf '{"source_commit":"%s","target":"%s","runtime_features":["plugins"],"version":"%s"}\n' "$revision" "$target" "$version" > "$stage/BUILD.json"
(cd "$stage" && shasum -a 256 bin/cayw bin/cayw-client bin/cayw-tui bin/cayw-webui "$@" BUILD.json LICENSE THIRD-PARTY-NOTICES third-party/CDLA-Permissive-2.0.txt third-party/pi-MIT.txt > SHA256SUMS)
for program in cayw cayw-client cayw-tui cayw-webui; do "$stage/bin/$program" --help >/dev/null; done
mv "$stage" "$output"
printf 'Bundle assembled: %s\n' "$output"
