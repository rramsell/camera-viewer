# Development plan: recordings, Proton Drive saves, admin panel, new UI

This repository is public. Never commit addresses, camera names, credentials,
footage or real screenshots. Use invented values in docs, tests and fixtures.

## Goal

1. The app opens on **live view**, as now.
2. A **Recordings** view plays the DVR's own recordings over TCP 9000. Its calendar
   greys out days with no recordings.
3. **Save** sends a recording straight to Proton Drive, folder `security_camera_footage`
   at the root, retrying with backoff until it succeeds.
4. An **Admin** panel shows health and manages the app from a phone.
5. The whole interface is redesigned, phone first.

**Not in scope:** continuous recording, any footage store on the host, changing DVR
settings, DVR firmware, push notifications, deleting anything from Proton Drive.

## Fixed decisions

| Topic | Decision |
|---|---|
| Source of recordings | The DVR only, using `docs/DVR_PROTOCOL.md` |
| DVR access | Read-only: the five listed messages, enforced by a closed Rust enum |
| Footage on the host | Never on disk, volume, log or browser storage. RAM only |
| Failed saves | Keep only the job's metadata; fetch the video from the DVR again on retry |
| Proton access | The official `proton-drive` CLI, pinned by version and SHA-512, run by Rust |
| Isolation | Uploads run in a separate `uploader` container. The viewer never holds the Proton session; the uploader never holds the DVR or web password |
| Times | DVR local time without a zone, end to end. Never convert through UTC or the browser's zone |
| Front end | Plain HTML, CSS and JS modules embedded in the binary. No framework, build step or third-party request |
| Licence | Write the protocol client from the spec. Do not read or copy AGPL implementations |

## Design

```
phone --HTTPS/WSS--> viewer --RTSP 554--> DVR   (live, unchanged)
                       |  \---TCP 9000--> DVR   (search, playback)
                       |
                       \--private network--> uploader --CLI--> Proton Drive
                                              (RAM spool)
```

### DVR client (`src/dvr/`)

- `codec.rs` scrambling, `wire.rs` pure encoding and parsing, `session.rs` the one
  shared login, `playback.rs` one stream. Parsing does no I/O, so it can be fuzzed.
- One main session, opened on demand, closed when idle for 5 minutes. A refused login
  blocks further attempts as the spec says and shows in Admin.
- At most 3 playbacks at once, one of them reserved for saves. Dropping a playback
  always closes its socket.

### Recordings API

All routes need sign-in and send `Cache-Control: no-store`.

| Route | Purpose |
|---|---|
| `GET /api/recordings/days?month=YYYY-MM` | Per day and camera: `yes`, `no` or `unknown` |
| `GET /api/recordings?date=YYYY-MM-DD` | Recordings per camera with start, end and size |
| `GET /ws/playback/{cam}?start=...&end=...` | Fragmented MP4 of one recording from `start` |

- A month is about 90 searches, or 12 s, so load it in the background and return at
  once with `unknown` for days not searched yet; the page polls. Warm this month and
  last at first use. Coalesce identical searches.
- Cache in memory only: today for 30 s, past days for 6 h, bounded in size. A failed
  search is `unknown`, **never** `no`: a grey day must mean the DVR said it is empty.
- Playback pipes frames through `ffmpeg -c copy` into the existing `Splitter`. Take
  the frame rate from the frame timestamps, not a constant.
- **Flow control:** the DVR sends faster than real time and a browser WebSocket gives
  no backpressure. The page grants credit as its buffer drains (target 20 to 30 s
  ahead); the server stops reading when credit runs out. If the DVR dislikes a long
  pause, close and reopen at the current position. Memory per viewer must be bounded.
- Existing limits and sign-out behaviour of `/ws/{cam}` apply here too.

### Saving

- `POST /api/saves` with camera, start and end. The range must lie in one recording
  that the DVR lists, and be at most 15 minutes. Also `GET /api/saves`, and
  `POST /api/saves/{id}/retry` and `/cancel`.
- The viewer owns the queue. `/data/saves.json` holds metadata only and is written
  with `files.rs`. One job runs at a time; the queue holds at most 100. An identical
  range already queued or saved returns the existing job.
- States: `queued`, `fetching`, `uploading`, `saved`, `retrying`, `paused`, `failed`,
  `cancelled`. After a restart, unfinished jobs go back to `queued`.
- The viewer streams H.264 to the uploader over the private network with a shared
  token from `just setup`. The uploader makes a normal faststart MP4 in tmpfs with
  `-c copy`, uploads it, checks it, deletes it and answers.
- Longer saves are split at keyframes into parts of at most 256 MiB, one in RAM at a
  time. The spool has a hard size limit, is emptied at start and after every job, and
  the container has no swap (`memswap_limit` equal to `mem_limit`).
- File name: `YYYY-MM-DD_HH-MM-SS_<camera>_<job id>[_partN].mp4`, with the camera name
  reduced to `[A-Za-z0-9-]`. The unique id makes a repeated upload safe to skip.
- Target `/my-files/security_camera_footage`; create it if missing. Report `saved`
  only after a listing shows the file at the expected size.

**Retry policy**

| Problem | Response |
|---|---|
| Network, timeout, DVR busy, Proton 5xx or rate limit, unknown error | Exponential backoff with full jitter: 30 s, doubling, at most 1 h. Never give up; mark "needs attention" after 24 h |
| Proton signed out | Pause the queue; Admin says how to reconnect; resume by itself afterwards |
| Proton storage full | Pause; check again hourly |
| Recording no longer on the DVR | `failed`, with a clear message |

### Uploader container

- A separate image target with the CLI, `pass` and `gnupg`. Non-root, read-only root,
  no capabilities, no published port, own volume for the Proton session.
- `PROTON_DRIVE_CREDENTIALS_STORE=pass`, never `unsafe_file`. `PROTON_DRIVE_LOG_LEVEL=WARNING`.
  Turn telemetry off if the CLI offers it.
- `just proton-login` prints the sign-in link in the terminal; `just proton-logout` ends it.
- The session covers the **whole Proton account** and an unattended key can be read by
  anyone controlling the host. Say so in SECURITY.md.
- Allow only the CLI subcommands needed. Pass arguments as an array, never a shell.

### Admin

- **Health:** DVR reachable on 554 and 9000, session state, each camera's last frame,
  bitrate and frame rate, ffmpeg processes, uptime and version.
- **Actions:** restart a camera's stream, rename a camera (saved in `/data`, applied
  without a restart), manage signed-in devices (moves in from `/devices`).
- **Saves:** queue, errors in plain words, retry, cancel, Proton connection state.
- Checking health must not start streams or trigger logins on every refresh.
- Everyone signed in is an administrator, as today. Removing devices and renaming
  need the web password again if it was not entered in the last 10 minutes; use the
  existing sign-in limiter.

### Interface

- Three destinations: **Live** (default), **Recordings**, **Admin**. Bottom bar on
  phones, side or top bar on wide screens. URLs work with Back and reload.
- **Live:** video first, camera strip below, clear live or reconnecting state.
- **Recordings:** calendar with grey, unselectable empty days; a skeleton, not grey,
  while a day is unknown; a camera filter; a 24-hour timeline of recordings and a list
  with times and lengths. Player has play, pause, scrub, 10 s back, next recording,
  1x and 2x, full screen, and **Save** with optional trimming.
- **Saving feedback:** a toast at once, then status on the recording and in Admin.
- Every view has designed loading, empty, error and offline states.
- One set of design tokens, dark and light. Text contrast at least 4.5:1, touch targets
  at least 44 px, visible focus, labels for screen readers, reduced motion respected.
  Works at 360 px, with safe areas and in landscape.
- Swiping still changes camera and must not fight the timeline.

## Security requirements

1. Sign-in on every new route and WebSocket; `same_origin` on every change.
2. Strict validation: configured cameras only, real dates, bounded ranges and bodies,
   unknown fields rejected.
3. A Content-Security-Policy without `unsafe-inline` scripts, plus `nosniff`,
   `frame-ancestors 'none'` and a no-referrer policy, on all pages.
4. No credentials, tokens, session ids or sign-in links in logs, errors or API output.
5. Untrusted lengths checked before allocating; no panic on any input from the DVR,
   browser, uploader or CLI.
6. Camera names and errors shown with `textContent`, never `innerHTML`.
7. Limits on playbacks, searches, queued jobs, memory and processes; all released on
   disconnect.
8. Existing container hardening kept; the published port stays on `127.0.0.1`.

## Tests

The existing 57 tests keep passing, except where behaviour changes on purpose.

| Kind | Covers |
|---|---|
| Unit | Codec vectors and round trips, wire parsing, times (leap day, DST change), cache states, backoff with paused time and seeded jitter, file names, job states |
| Fake DVR | In-process TCP server speaking the spec: login refusal, drop mid-frame, stall, garbage, empty range, slow search, oversized lengths |
| Fake Proton CLI | Success, each error in the retry table, hang, crash after upload, wrong size |
| Property and fuzz | Every DVR parser: no panic and bounded memory on arbitrary bytes |
| Security | Each route without sign-in and from another origin, traversal and argument injection in names, stored XSS in camera names, limits, secrets absent from logs, only five message types can be sent |
| No footage left | After success, failure, cancel and kill: spool empty, nothing but metadata in `/data` |
| Regression | Live view, snapshots, sign-in, devices, sign-out ending open streams, `just setup` with an old `.env` |
| Browser | Playwright against the fake DVR at 360x800, 390x844 and 1280x800, with axe checks |
| Live smoke | Ignored by default; real DVR, read-only, one login per run, no footage written |

`just check` runs format, lint and tests. Add `just e2e` and `just audit`
(`cargo audit` and `cargo deny`). Add CI if there is none; it must need no secrets.
