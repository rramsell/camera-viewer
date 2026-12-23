# Baseline before the recordings work

Recorded on 2026-12-23 at `67b614f`: `cargo fmt --check` clean, `cargo clippy
--all-targets -- -D warnings` clean, `cargo test` 57 passed, 0 failed, 0 ignored.

Behaviour that must not regress:

**Live view**
- One ffmpeg per camera and quality, shared by at most 10 viewers. It lingers 20 s after
  the last one leaves, so switching back is instant.
- A viewer who joins late gets the init segment and everything since the last keyframe;
  one who falls 64 fragments behind skips to the next keyframe.
- A browser that accepts nothing for 10 s is dropped. Total queued video is bounded.
- The page reconnects by itself with a growing delay, and stops the stream while hidden.
- Snapshots are cached for 20 s and refreshed in the background; one capture per camera.
- Unknown cameras are 404; `/snap` and `/ws` without a sign-in are 401.

**Sign-in**
- Trusted devices stay signed in for 400 days, sliding on use. Others last 12 hours,
  in memory only.
- Ten wrong passwords, then two attempts a minute, across all clients.
- `__Host-session` cookie: HttpOnly, Secure, SameSite=Lax. Only its hash is stored.
- Every POST and WebSocket handshake needs this site's own `Origin`.
- Changing the web password signs out every device.

**Devices**
- Listed under Admin (`/devices` leads there since the redesign).
- Listed most recently used first, removable one at a time or all others at once.
- Signing out, removal or expiry closes that device's open streams at once with close
  code 4001, which sends the page to `/login`.

**Container**
- Non-root, read-only root, no capabilities, 1 GB of memory, 400 processes, published on
  `127.0.0.1` only. SIGTERM closes streams at once and saves the device list.
