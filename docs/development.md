# Build from source

On an Apple Silicon Mac, install the Xcode Command Line Tools, [rustup](https://rustup.rs/), [just](https://github.com/casey/just), and the [dependency preparation tools](../patches/README.md). For chat, use the same [CLI setup as the packaged app](../README.md#install-on-mac).

## Run locally

The source build shares the [installed app’s data](chat-workspace.md#local-data) by default. For an isolated checkout, set `SMALLER_TALK_DATA_DIR` to a separate directory in your shell before running any setup or launch commands.

1. For a new database, run `just db-setup`. This runs `db-create` followed by `db-migrate`. For an existing database, quit the app, [make a backup](chat-workspace.md#local-data), then run `just db-migrate`.
2. Run `just run`. For automatic restarts on source changes, run `cargo install cargo-watch --locked` once and use `just dev`.

Run `just` to list recipes. They use rustup’s [pinned toolchain](../rust-toolchain.toml) and prepare dependencies automatically. Before running Cargo directly, [restore the patched dependencies](../patches/README.md).

## Mobile reader

The Mac embeds a prebuilt React app. Follow [mobile development](mobile-development.md) to rebuild it, run the synthetic demo or manage test certificates. The project skill [`$smaller-talk-mobile`](../.agents/skills/smaller-talk-mobile/SKILL.md) summarizes the workflow for Codex and Claude. In a chat assigned to this checkout, type `$smaller-talk-mobile` or refresh the Skills picker. Merging source and publishing a release are separate operations.

## Checks

Run `just format-check`, `just lint`, `just check`, and `just test`. Use `just format` to apply formatting and `just build` for an optimized build in `target/release/`.

The optional provider tests send synthetic prompts and a test image to signed-in providers and consume quota.

```sh
SMALLER_TALK_LIVE=1 SQLX_OFFLINE=true cargo test -p smaller-talk-desktop --test live_providers --locked -- --ignored --nocapture
```

## Refresh SQLx metadata

Normal builds use the checked-in query descriptions in `.sqlx/`. After changing SQL or migrations, migrate a development database and regenerate the descriptions against it. Install the SQLite-enabled CLI if needed.

```sh
cargo install sqlx-cli --version 0.8.6 --no-default-features --features sqlite,rustls
```

Replace the example path with the absolute path to your development database.

```sh
DATABASE_URL=sqlite:///absolute/path/to/chats.sqlite3 cargo sqlx prepare --workspace
```

## Project references

- [Choosing and testing a local extension](extensions.md)
- [Installing extensions from the composer](extension-install.md)
- [GPUI Kit input and rendering](gpui-kit-migration.md)
- [Local chat extension](chat-extension.md)
- [Local panels](local-panel.md)
- [Memory benchmarks](memory-benchmark.md)
- [iPhone setup and removal](mobile-setup.md)
- [Obsidian backlog guide](<../vault/Backlog Guide.md>)
