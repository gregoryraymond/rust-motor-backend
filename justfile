# rust-motor-backend build/deploy helpers. Run `just` to list recipes.
# The default cargo target is x86_64-unknown-linux-musl (see .cargo/config.toml),
# so `just build` produces a static Linux binary for the Synology NAS.

set shell := ["pwsh", "-NoProfile", "-Command"]

nas      := "admin@TheHive"
ssh_port := "812"
bin      := "rust-motor-backend"
musl     := "x86_64-unknown-linux-musl"

# List available recipes
default:
    @just --list

# Build the static Linux (musl) server binary -> target/<musl>/release/{{bin}}
build:
    cargo build --release --bin {{bin}}

# Run the backend locally on THIS machine (host target, not musl) for dev.
# Serves on 0.0.0.0:3030; loads OTA_USER/OTA_PASS/DEVICE_TOKEN from .env (like
# the debugger). Writes firmware/ and snapshots/ into the current dir.
run:
    if (Test-Path .env) { Get-Content .env | ForEach-Object { if ($_ -match '^\s*([^#=][^=]*)=(.*)$') { [Environment]::SetEnvironmentVariable($matches[1].Trim(), $matches[2].Trim()) } } }; cargo run --target {{host_triple}} --bin {{bin}}

# Build, then copy the binary to the NAS /tmp (swap it in with `just install`).
# -O forces the legacy SCP protocol; Synology's sshd has no SFTP subsystem.
deploy: build
    scp -O -P {{ssh_port}} target/{{musl}}/release/{{bin}} {{nas}}:/tmp/{{bin}}
    @Write-Host "Copied to {{nas}}:/tmp/{{bin}} — now run:  just install"

# On the NAS: stop service, swap binary, start service (run over ssh).
# -t allocates a tty so sudo can prompt for your password.
install:
    ssh -t -p {{ssh_port}} {{nas}} "sudo systemctl stop rust-backend && sudo cp /tmp/{{bin}} /usr/bin/{{bin}} && sudo chmod +x /usr/bin/{{bin}} && sudo systemctl start rust-backend && sudo systemctl status rust-backend --no-pager"

# Generate the OTA signing keypair on this host (not the musl target).
keygen:
    cargo run --quiet --target {{host_triple}} --bin fwkeygen

host_triple := "x86_64-pc-windows-msvc"
