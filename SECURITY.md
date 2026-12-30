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
- The viewer's container has to reach the DVR, so it is on an ordinary Docker network. From
  there it can reach everything else on the home network too, and this computer, with Docker
  Desktop even programs that listen only on the computer's own loopback address.
- The proxy's container is on an ordinary network as well, for that is its way to Proton. Only
  its program, which connects to nothing but Proton's public addresses, keeps it from the home
  network and this computer. Someone who took over that program would reach both.
- Only the uploader has no way there at all: its two networks lead nowhere, and this computer
  has no address on them. That takes Docker 28. The uploader checks it when it starts, and
  otherwise says so in its log and does nothing.
- When a program in a container crashes, WSL can write a copy of its memory to the Windows disk
  (`%LOCALAPPDATA%\Temp\wsl-crashes`), with the video and secrets in it. `compose.yaml` stops
  that with a core limit of 1; 0 was tried and does not. No setting on the computer is needed.
  Containers started in another way do not have the limit.

## Signed-in devices

A trusted device stays signed in. Whoever holds it unlocked can do this without the password:

- watch every camera, in at most three of the ten places at each quality, and see its still
  pictures;
- list and play every recording on the DVR, two at a time;
- save any of them to Proton Drive, with up to 40 waiting that were asked for on that device,
  and try again, send again or cancel any save, also those of other devices;
- restart a camera's stream, which interrupts everyone watching it for a moment;
- see all of Admin: camera names, technical details, saves, and the labels and times of the
  signed-in devices;
- add lines to the viewer's log;
- try passwords, ten at once and then two a minute;
- sign itself out.

Removing devices and renaming cameras need the web password, which is good for 10 minutes, so a
phone that was unlocked just after signing in can do those as well. Nothing in the pages can
change other settings, show a password, or delete anything from the DVR or Proton Drive.

- For a lost phone, see [the README](README.md#if-a-phone-is-lost).
- Wrong passwords at the sign-in page count towards one limit for everybody, since all of
  them seem to come from the same address. So **someone on your tailnet can keep new devices
  from signing in** for as long as they go on guessing. Devices that are signed in have a
  limit of their own each, and can still enter the password and remove others.
- If signing out or removing a device cannot be written to the disk, the page says so: it is
  signed out now, but may be signed in again after a restart.

## The Proton session

`just proton-login` stores a session that can reach **the whole Proton account's Drive**,
not only the folder for recordings. Proton offers no narrower one.

- Only the uploader container has it, in the `proton` volume. The viewer, which is what the
  network can reach, does not, and can only ask the uploader to save a video. The uploader
  gets neither the DVR's password nor the web password.
- The uploader publishes no port and accepts nothing without the shared token. The
  connection between the two is plain HTTP, on a Docker network that only they are on.
- The session is encrypted with a GPG key that has no passphrase, since nobody is there to
  type one, and that is kept in the same volume. So **anyone who controls this machine, can
  run Docker commands on it, or gets a copy of the volume can use the session.** Do not back
  that volume up to a shared place.
- If you suspect that happened, end the session in your Proton account's list of sessions,
  which works from anywhere, then run `just proton-logout`.
- Proton's tool is downloaded at a pinned version, and the build stops if its SHA-512
  differs.
- It has no way to the internet, the home network or this computer but through a small proxy
  in a container of its own, which knows no secrets. That connects only to port 443 of
  `drive-api.proton.me` and of Proton's storage hosts (`*-storage.proton.me`), and only at
  public addresses. It logs the hosts it was asked for, once each. What passes through is
  encrypted between the tool and Proton.
- ffmpeg, which reads whatever the DVR sends, runs in the viewer and not in the uploader. The
  uploader gets finished files and does not look into them. A DVR that could take over ffmpeg
  would get what the viewer has, the DVR's and the web password and the uploader's token, but not
  the Proton session. ffmpeg is not given those secrets when it starts, except the DVR's password
  where it needs that to connect, but it runs as the same user as the viewer, so do not count on it.
- The uploader can connect to the viewer's page like anyone on your tailnet. So if it were taken
  over, it could keep new devices from signing in by posting wrong passwords, but could not
  sign in itself.
- Strangers cannot use up the viewer's connections either: theirs are closed after each answer,
  and when all 256 are taken, a new one replaces the oldest of theirs.
- Besides the session, the tool keeps a cache and a log in the same volume: encrypted entries
  and Proton's own numbers for files and folders, times and rough sizes. In a real upload,
  no video, file name, e-mail address, sign-in link or readable session was found there.
  The viewer's `data` volume does list the saves, with camera names and times.
- It has no switch for telemetry. It follows the privacy settings of the Proton account as
  they were at sign-in, so turn them off first. Its crash reporter starts before it
  has read them.

## Checks

[docs/CHECKS.md](docs/CHECKS.md) names the test that proves each security requirement.
`just audit` looks for known problems in the dependencies, and `just versions` for newer versions
of ffmpeg and Proton's tool. CI runs both every week.
