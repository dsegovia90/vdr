# vdr -- common commands. `just` lists them.
#
# Room URLs carry join tokens, so they live in `.env` (gitignored), not here:
#   VDR_ROOM=https://relay.example.com:4443/<room>?jwt=<token>

set dotenv-load

app    := justfile_directory() / "app"
bundle := app / "target/dx/vdr/release/macos/Vdr.app/Contents/MacOS/vdr"
log    := env("RUST_LOG", "vdr=info,moq_audio=info")
# The Linux box `package-linux` builds on, as an ssh host.
LINUX_HOST := env("LINUX_HOST", "desktop")

default:
    @just --list

# Hot-reloading dev window (debug build). Flags: just dev --loopback
dev *args:
    cd {{app}} && dx serve --renderer native {{ if args == "" { "" } else { "--args=\"" + args + "\"" } }}

# Release bundle: styled, and the build to measure anything on.
build:
    cd {{app}} && dx build --renderer native --release

# Run the release bundle with flags, logging to the terminal.
run *args: build
    RUST_BACKTRACE=1 RUST_LOG={{log}} {{bundle}} {{args}}

# In-process camera -> H.264 -> screen round trip, audio included.
loopback: (run "--loopback")

# Join the room in .env's VDR_ROOM; output also goes to ~/vdr-call.log.
call room=env("VDR_ROOM", ""): build
    @test -n "{{room}}" || { echo "set VDR_ROOM in .env, or: just call '<url>'"; exit 1; }
    RUST_BACKTRACE=1 RUST_LOG={{log}} {{bundle}} --relay '{{room}}' 2>&1 | tee ~/vdr-call.log

# Join a room on a local relay (start one with `just relay`).
local room="dev": (run "--relay http://localhost:4443/" + room)

# The stock moq relay on localhost:4443, self-signed, anonymous.
relay:
    cd ~/projects/demos/moq && cargo build --release --bin moq-relay
    cd ~/projects/demos/moq/demo/relay && RUST_LOG=info ../../target/release/moq-relay localhost.toml

# Join http://localhost:<port>/<room>, or iroh://<id>/<room> with the id it prints.
# Its key is relay/dev.key (gitignored), made on first run.

# Our relay (relay/), self-signed and anonymous, with its peer-to-peer listener.
vdr-relay port="4444":
    cd {{app}} && cargo build --release -p vdr-relay
    RUST_LOG=info {{app}}/target/release/vdr-relay {{justfile_directory()}}/relay/localhost.toml --listen '[::]:{{port}}' --web-http-listen '[::]:{{port}}' --p2p-key {{justfile_directory()}}/relay/dev.key

# Lints and unit tests. CI runs the same, with clippy warnings as errors.
check:
    cd {{app}} && cargo clippy --workspace --all-targets && cargo test --workspace

# Regenerate the stylesheet by hand, to see errors dx would hide.
tailwind:
    cd {{app}} && ~/.dx/tools/tailwindcss-v4.1.5/tailwindcss --input tailwind.css --output assets/tailwind.css

# Did a call meet the quality bar? Pass each participant's --stats file.
report +files:
    cargo run --manifest-path {{app}}/Cargo.toml --release --bin call-report -- {{ files }}

# Release packages are built by GitHub Actions (.github/workflows/release.yml)
# from the same scripts; these recipes are for a local build.

# Mac zip into dist/.
package-mac:
    deploy/client/package-macos.sh

# Portable Linux tarball, built over ssh on LINUX_HOST, copied into dist/.
package-linux:
    #!/usr/bin/env bash
    set -euo pipefail
    commit=$(git rev-parse --short HEAD)
    rsync -a --delete --exclude '/app/target' --exclude '/target' --exclude '/dist' \
      --exclude '/.claude' --exclude '/doc/dstack' --exclude '/.env' ./ {{LINUX_HOST}}:projects/vdr/
    ssh {{LINUX_HOST}} "cd ~/projects/vdr && VDR_COMMIT=$commit deploy/client/build-linux-portable.sh"
    scp -q "{{LINUX_HOST}}:projects/vdr/dist/vdr-linux-x86_64-$commit.tar.gz" dist/
    echo "dist/vdr-linux-x86_64-$commit.tar.gz"

# Linux log: dist/linux-build.log.

# Both packages at once: macOS here, Linux on LINUX_HOST; clears old ones first.
package:
    #!/usr/bin/env bash
    set -uo pipefail
    rm -f dist/vdr-*.zip dist/vdr-*.tar.gz
    mkdir -p dist
    just package-linux > dist/linux-build.log 2>&1 &
    linux=$!
    just package-mac; mac=$?
    wait $linux; linux=$?
    if [ $linux -eq 0 ]; then rm -f dist/linux-build.log; else echo "linux failed, see dist/linux-build.log:"; tail -5 dist/linux-build.log; fi
    echo; ls -1 dist/vdr-* 2>/dev/null
    exit $(( mac || linux ))

alias binaries := package
# Not GitHub CI (that is `just check`, with warnings as errors): an older name
# for building both packages locally.
alias ci := package

# Follow this machine's app log (what testers send after a bad call).
log:
    tail -f ~/Library/Application\ Support/vdr/vdr.log

# Regenerate THIRD_PARTY_LICENSES after a dependency change; the packages copy
# it. Needs cargo-about: cargo install cargo-about --locked --features cli
notices:
    cd {{app}} && cargo about generate --locked --fail --features wayland-share about.hbs -o ../THIRD_PARTY_LICENSES
