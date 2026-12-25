#!/bin/bash
set -u

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd) || exit 1
if [[ $# -ne 1 || ! -f "$1/config.json" ]]; then
    printf 'Usage: %s <demo mobile directory>\n' "$0" >&2
    exit 2
fi
setup=$(cd -- "$1" && pwd) || exit 1

# Finder starts the launcher with a shorter PATH than an interactive shell.
if ! command -v pnpm >/dev/null && [[ -d "$HOME/.nvm/versions/node/v22.23.5/bin" ]]; then
    export PATH="$HOME/.nvm/versions/node/v22.23.5/bin:$PATH"
fi
export PATH="$HOME/.cargo/bin:$PATH"
export SQLX_OFFLINE=true
if ! command -v pnpm >/dev/null || ! command -v cargo >/dev/null; then
    printf 'Install the pinned Node, pnpm and Rust tools in docs/mobile-development.md.\n' >&2
    exit 1
fi

build() {
    (
        cd "$repo/crates/mobile/web" || exit 1
        if [[ ! -d node_modules ]]; then
            pnpm install --frozen-lockfile || exit 1
        fi
        pnpm build
    ) && cargo build --manifest-path "$repo/Cargo.toml" --locked -p smaller-talk-mobile --example demo
}

cd "$repo" || exit 1
build || exit 1
demo=target/debug/examples/demo
while true; do
    status=0
    "$demo" "$setup" --with-updates || status=$?
    if [[ "$status" -ne 75 ]]; then
        exit "$status"
    fi
    if build; then
        printf '\nUpdate ready. Reload the phone page when the address appears.\n'
    else
        printf '\nUpdate failed. Reopening the last successful build.\n' >&2
    fi
done
