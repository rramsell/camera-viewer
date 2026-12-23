# Camera Viewer

A low-latency web viewer for Swann DVR cameras, installable as a phone app.

The server repackages each camera's H.264 stream into fragmented MP4 with
`ffmpeg -c:v copy` (no re-encoding) and relays it over a WebSocket. The browser
decodes it with Media Source Extensions, so the server uses very little CPU.
Everyone watching the same camera shares one ffmpeg process, and a viewer joining
a running stream starts at once from the most recent keyframe.

It also lists and plays the recordings on the DVR itself, read-only, through its TCP
port 9000, and can save them to Proton Drive. The pages use a small [API](docs/API.md).

## Requirements

- [Docker](https://docs.docker.com/get-docker/) with Compose v2.24 or later
- [just](https://github.com/casey/just) (optional; each recipe is a plain `docker compose` command)
- [Tailscale](https://tailscale.com/download) (optional, for access away from home)

## Quick start

```sh
just setup   # asks for the DVR login, camera names and a web password; writes .env
just up      # builds and starts the viewer and the uploader
```

Open `https://localhost:47654` and sign in. Browsers show a certificate warning
for this address because the certificate is self-signed; use Tailscale Serve
(below) for a trusted one.

Without `just`:

```sh
docker compose build viewer && docker compose run --rm setup
docker compose up --build -d viewer uploader
```

## Commands

| Command        | Description                                              |
|----------------|----------------------------------------------------------|
| `just setup`   | Create or update `.env` interactively                    |
| `just up`      | Build and start the viewer and the uploader              |
| `just down`    | Stop both                                                |
| `just restart` | Restart without rebuilding (picks up `.env` changes)     |
| `just logs`    | Follow the logs                                          |
| `just status`  | Show container status                                    |
| `just proton-login`  | Connect Proton Drive: shows a link to open         |
| `just proton-logout` | Disconnect Proton Drive                            |
| `just serve`   | Publish on this machine's Tailscale name                 |
| `just unserve` | Stop publishing on Tailscale                             |
| `just check`   | Format, lint and test (needs Rust and ffmpeg)            |
| `just e2e`     | Test the pages in Chromium (also needs Node 22)          |
| `just shots`   | Take pictures of every view, with invented recordings    |
| `just containers` | Test the real images with a fake DVR and a fake Proton |

## Remote access with Tailscale

1. In the Tailscale admin console, enable **MagicDNS** and **HTTPS Certificates**.
2. Run `just serve`.
3. Open `https://<machine>.<tailnet>.ts.net` on any device in your tailnet. The
   certificate is trusted, so the site can be installed with **Add to Home screen**.

The viewer's own port is bound to `127.0.0.1`, so other devices, including those on
the home network, can reach it only through Tailscale. Nothing is exposed to the
internet; do not use Tailscale Funnel or a router port-forward.

## Saving to Proton Drive

1. In your Proton account's privacy settings, turn off the collection of usage data and
   crash reports. Proton's tool follows that setting, and reads it when you sign in.
2. Run `just setup` once if your `.env` is older than this feature: it adds
   `UPLOADER_TOKEN` and keeps the rest. Then `just up`.
3. Run `just proton-login` and open the link it shows. Never paste that link anywhere else.

Then **Save** in the player saves the whole recording, and **Trim** a part of up to
15 minutes. Files go to the folder `security_camera_footage`, named after the time and
the camera. Long ones are sent in parts of about 250 MB.

- **Until a recording says Saved, the only copy is on the DVR**, which deletes its oldest
  recordings to make room. Saved means that Proton lists the file at its full size.
- Failed saves are tried again by themselves for as long as the DVR has the recording.
  **Admin** lists them, with Retry and Cancel.
- Video passes through the uploader's memory only and is never written to this machine's disk.
- Nothing in Proton Drive is ever deleted, moved or shared by this program.

## Configuration

`just setup` writes these to `.env`:

| Variable      | Default            | Description                                          |
|---------------|--------------------|------------------------------------------------------|
| `DVR_HOST`    | `192.168.1.100`    | DVR IP address                                       |
| `DVR_PORT`    | `9000`             | DVR port for recordings; rarely needs setting        |
| `DVR_USER`    | `admin`            | DVR username                                         |
| `DVR_PASS`    |                    | DVR password                                         |
| `CAMERAS`     | `1,2,3`            | DVR channels to show                                 |
| `NAMES`       |                    | Display names, e.g. `1=Garage,2=Garden`          |
| `UI_PASSWORD` |                    | Password for the web page, 12+ characters (required) |
| `TLS_HOSTS`   | `localhost,127.0.0.1` | Names and IPs in the self-signed certificate      |
| `STREAM`      | `main`             | Default quality: `main` (HD) or `sub` (low-res)      |
| `CODEC`       | `avc1.640028`      | H.264 codec string given to the browser              |
| `UPLOADER_TOKEN` |                 | Shared by the viewer and the uploader; made by `just setup` |

## Sign-in

Ticking **Trust this device** keeps that browser signed in, including across
restarts. Signed-in devices are listed and can be removed under **Admin**. Other sign-ins end when the browser closes, or after 12 hours. Changing the
web password signs every device out. After ten wrong passwords in a row, new
sign-ins are limited to two attempts a minute; signed-in devices are unaffected.

## Project layout

```
src/
  main.rs       routes and server start-up
  pages.rs      the page, its scripts and styles, and security headers
  config.rs     settings from the environment
  auth.rs       sign-in, sign-out and the list of devices
  limit.rs      rate limiting
  files.rs      private, crash-safe file writes
  devices.rs    persistent signed-in device store
  stream.rs     WebSocket video relay for each viewer
  feed.rs       one shared ffmpeg per camera and quality
  dvr/          read-only client for the DVR's recordings
  recordings.rs which days have recordings, and the list of them
  replay.rs     WebSocket playback of one recording
  source.rs     one stretch of recorded video from the DVR
  saves/        the queue of recordings to save, and the fetching of them
  uploader/     the second container: makes the files and runs Proton's tool
  problem.rs    what can go wrong with a save
  mp4.rs        splits fragmented MP4 and finds keyframes
  snapshot.rs   cached still images for the camera picker
  tls.rs        self-signed certificate and connection limit
  setup.rs      interactive .env writer
web/            the pages: plain HTML, CSS and JavaScript modules, built into the binary
examples/       a stand-in for Proton's tool, for tests
e2e/            tests of the pages and of the containers; not part of the images
assets/         app icons
```

## Notes

- The viewer runs only while its host is awake with Docker running.
- One ffmpeg runs per camera and quality being watched, and keeps running for 20 s
  after the last viewer leaves so switching back is instant.
- At most two recordings play at once; a third place is kept for saving. Playing one
  never writes video to disk.
- The image builds a minimal static ffmpeg (RTSP and H.264 in, MP4 and JPEG out) on first
  build; this takes about a minute and is cached afterwards. It builds for
  `linux/arm64` (Raspberry Pi) as well.
- Certificates, signed-in devices and the list of saves are stored in the `data` Docker
  volume, and the Proton session in the `proton` volume.

## License

[MIT](LICENSE). See [SECURITY.md](SECURITY.md) for reporting problems and
deployment notes.
