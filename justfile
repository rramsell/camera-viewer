set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

port := "47654"

# List available recipes
default:
    @just --list

# Create or update .env interactively
setup:
    docker compose build viewer
    docker compose run --rm setup

# Build and start the viewer in the background
up:
    docker compose up --build -d viewer

# Stop the viewer
down:
    docker compose down

# Restart the viewer without rebuilding, with the current .env
restart:
    docker compose up -d --force-recreate viewer

# Follow the viewer's logs
logs:
    docker compose logs -f viewer

# Show container status
status:
    docker compose ps

# Publish the viewer on this machine's Tailscale name with a trusted certificate
serve:
    tailscale serve --bg https+insecure://localhost:{{port}}

# Stop publishing on Tailscale
unserve:
    tailscale serve --https=443 off

# Format, lint, type-check and test (requires a local Rust toolchain and ffmpeg)
check:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo build --quiet --example fake_proton
    cargo test --quiet

# Test the pages in a browser, against a fake DVR (also requires Node 22)
e2e:
    npm --prefix e2e ci --no-audit --no-fund
    npm --prefix e2e run browser
    npm --prefix e2e run unit
    npm --prefix e2e test

# Take pictures of every view, with invented recordings, into e2e/screenshots
shots:
    npm --prefix e2e run shots
