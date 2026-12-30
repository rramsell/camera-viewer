set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

port := "47654"

# List available recipes
default:
    @just --list

# Create or update .env interactively
setup:
    docker compose build viewer
    docker compose run --rm setup

# Older versions cannot keep the uploader away from this computer; see compose.yaml
[private]
docker-28:
    @echo "Docker {{ if semver_matches(replace_regex(`docker version --format '{{.Server.Version}}'`, '[-+].*', ''), '>=28') == 'true' { 'is new enough' } else { error('Docker 28 or later is needed: update Docker, then try again') } }}"

# Build and start the viewer, the uploader and its proxy in the background
up: docker-28
    docker compose up --build -d viewer uploader proxy

# Stop them
down:
    docker compose down

# Restart them without rebuilding, with the current .env
restart: docker-28
    docker compose up -d --force-recreate viewer uploader proxy

# Follow the logs
logs:
    docker compose logs -f viewer uploader proxy

# Show container status
status:
    docker compose ps

# Sign in to Proton: shows a link to open in a browser, and waits
proton-login:
    docker compose exec uploader proton-drive auth login

# Sign out of Proton
proton-logout:
    docker compose exec uploader proton-drive auth logout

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

# Look for known problems and unexpected licences in the dependencies (requires cargo-audit and cargo-deny)
audit:
    cargo audit --deny warnings
    cargo deny check
    npm --prefix e2e audit

# See whether ffmpeg or Proton's tool, which the Dockerfile pins, has a newer version (requires Node 22)
versions:
    node scripts/versions.mjs

# Test the pages in a browser, against a fake DVR (also requires Node 22)
e2e:
    npm --prefix e2e ci --no-audit --no-fund
    npm --prefix e2e run browser
    npm --prefix e2e run unit
    npm --prefix e2e test

# Take pictures of every view, with invented recordings, into e2e/screenshots
shots:
    npm --prefix e2e run shots

# Test the real images together, with a fake DVR and a fake Proton (also requires Node 22)
containers:
    node e2e/containers/run.mjs
