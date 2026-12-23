# Security

## Reporting a problem

Please report vulnerabilities privately with **Security > Report a vulnerability**
on this repository's GitHub page, not in a public issue. This is a hobby project;
only the latest version is supported.

## Deployment notes

- Reach the viewer through Tailscale Serve. Do not forward its port on a router
  or publish it with Tailscale Funnel.
- `.env` holds the DVR and web passwords in plain text. Keep it out of synced
  folders and readable only by you.
- Anyone who can run Docker commands on the host can read both passwords, from
  the container's environment and ffmpeg's arguments.
- Pages may run only this site's own scripts and load only from this site
  (`Content-Security-Policy`). The referrer policy is `same-origin`, not `no-referrer`,
  because the check that a form came from this site needs its `Origin` header.
- RTSP between the viewer and the DVR is not encrypted. Neither is the DVR's port 9000,
  used for recordings: it sends the DVR password in a form anyone on that network can
  read.

## The Proton session

`just proton-login` stores a session that can reach **the whole Proton account's Drive**,
not only the folder for recordings. Proton offers no narrower one.

- Only the uploader container has it, in the `proton` volume. The viewer, which is what the
  network can reach, does not, and can only ask the uploader to save a video. The uploader
  gets neither the DVR's password nor the web password.
- The uploader publishes no port and accepts nothing without the shared token. The
  connection between the two is plain HTTP, on a Docker network that only they are on. On a
  Linux host, programs on the host itself can reach container addresses, so there the token
  is what stops them.
- The session is encrypted with a GPG key that has no passphrase, since nobody is there to
  type one, and that is kept in the same volume. So **anyone who controls this machine, can
  run Docker commands on it, or gets a copy of the volume can use the session.** Do not back
  that volume up to a shared place.
- If you suspect that happened, end the session in your Proton account's list of sessions,
  which works from anywhere, then run `just proton-logout`.
- Proton's tool is downloaded at a pinned version, and the build stops if its SHA-512
  differs. It is closed off from everything but the internet and the viewer.
- It has no switch for telemetry. It follows the privacy settings of the Proton account as
  they were at sign-in, so turn them off first. Its crash reporter starts before it
  has read them.
