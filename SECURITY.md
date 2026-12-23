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
- RTSP between the viewer and the DVR is not encrypted. Neither is the DVR's port 9000,
  used for recordings: it sends the DVR password in a form anyone on that network can
  read.
