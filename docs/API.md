# API

Everything needs the sign-in cookie; without it the answer is 401. Answers are never
cached (`Cache-Control: no-store`). Unknown or malformed parameters give 400. Times are
the DVR's local clock, `YYYY-MM-DDTHH:MM:SS`, with no zone: show them as they are and
never pass them through `Date` as UTC.

Error codes, wherever an `error` or `code` appears:

| Code            | Meaning                                                              |
|-----------------|----------------------------------------------------------------------|
| `login_refused` | The DVR refused the login; no other is tried for 15 minutes          |
| `unreachable`   | No connection to the DVR                                             |
| `lost`          | The DVR stopped responding                                           |
| `failed`        | The DVR or ffmpeg answered with an error or something unreadable     |
| `busy`          | Playback only: both places for viewers are taken, also on resuming   |
| `empty`         | Playback only: the range has no video                                |
| `paused`        | Playback only: no credit for 11 minutes                              |
| `bad_request`   | Playback only: the page sent a message that is not listed below      |

Saves have codes of their own, listed with them.

## `GET /api/recordings/days?month=YYYY-MM`

```json
{
  "month": "2026-12",
  "days": [
    { "date": "2026-12-01", "cameras": { "1": "yes", "2": "no", "3": "unknown" } }
  ],
  "pending": true,
  "error": null
}
```

- Always answers at once, with every day of the month and every configured camera.
- `no` means the DVR recently said there is nothing. Anything else is `unknown`.
- While `pending` is true, ask again about once a second. A month takes about 10 s.
- `unknown` with `pending` false means the search failed; `error` says why. Asking again
  after 10 s tries again.
- A day that may be today goes back to `unknown` after 30 s until it is searched again, so
  keep showing the last known state meanwhile.

## `GET /api/recordings?date=YYYY-MM-DD`

```json
{
  "date": "2026-12-10",
  "cameras": [
    {
      "id": 1,
      "recordings": [
        { "start": "2026-12-10T08:00:00", "end": "2026-12-10T08:00:35", "size": 18920448 }
      ],
      "error": null
    },
    { "id": 2, "recordings": null, "error": "lost" }
  ]
}
```

- Waits for the DVR, usually well under a second and at most 15 s. Always 200 once the
  request is valid; each camera succeeds or fails by itself.
- `recordings` is `null` when it is not known, and `[]` when there are none.
- In order of start time. `size` is in bytes, as listed by the DVR.

## `GET /ws/playback/{camera}?start=TIME&end=TIME`

A WebSocket. `start` and `end` are times as above, at most 24 hours apart. Encode them
with `encodeURIComponent`. To seek, close it and open another at the new time.

Refused with 401 (not signed in), 403 (another site's page), 404 (no such camera) or 400
(bad range); a browser shows all of these as close code 1006.

**From the server**

- Text `{"type":"start","time":"2026-12-10T08:00:00","codec":"avc1.64002A","frame_rate":15}`,
  once, before any video. Video time 0 is `time` on the DVR's clock. Use `codec` for the
  source buffer.
- Binary: the fMP4 initialization segment, then one fragment per message. Video times
  start at 0, so the default `segments` mode works.
- Text `{"type":"time","media":12.4,"time":"2026-12-10T08:03:00"}`: after a break in the
  recording, video time `media` is `time` on the DVR's clock, and later times follow on.
- Text `{"type":"end"}` after the last fragment, then close code 1000.
- Text `{"type":"error","code":"busy"}`, then close code 4002. Do not reconnect by itself.
- Close code 4001: signed out. Go to `/login`.

**From the page**

- Text `{"type":"credit","until":42.5}`: send video up to this video time, in seconds.
  It is absolute, so sending it again or losing count does no harm. Any other message
  closes the socket.

The server starts with a credit of 10 s. Send `until = currentTime + 25` about once a
second. While paused, just stop raising it: video resumes without a gap for up to
11 minutes. After 60 s the place is given to anyone who wants it, so resuming later than
that can fail with `busy`. A page that takes no data for 10 s although it has credit is dropped.

## `GET /api/saves`

```json
{
  "proton": "connected",
  "saves": [
    {
      "id": "3f1c09ab", "camera": 1,
      "start": "2026-12-10T08:00:00", "end": "2026-12-10T08:01:00",
      "state": "retrying", "error": "network", "retry_in": 42,
      "needs_attention": false, "created": 1781000000, "updated": 1781000060,
      "files": [], "missing": 0
    }
  ]
}
```

- `proton`: `connected`, `signed_out`, `trouble` (Proton can't be reached), `unreachable`
  (the uploader isn't running), `not_set_up` (no `UPLOADER_TOKEN`) or `checking`.
- `state`: `queued`, `fetching`, `uploading`, `saved`, `retrying`, `paused` (waiting for
  Proton), `failed` or `cancelled`. Only `saved` means that there is a second copy.
- `retry_in` is in seconds, or `null` if it is not waiting for a time. `needs_attention`
  means that it has not worked for a day.
- `files` are the names of the parts that Proton lists so far.
- `missing` is how many seconds of video the DVR does not have, and so neither do the files.
  It adds up gaps of over 2 s, and of over 0.25 s if those come to more than a second.
  Above 0, a `saved` job is to be shown as saved with gaps. If more than half is missing,
  it is not saved but retried, as `short`.
- `error`: `login_refused`, `dvr_unreachable`, `dvr_lost`, `dvr_failed`, `dvr_busy`,
  `growing` (still being recorded), `short` (the DVR sent less than asked for), `too_much` (it
  sent far more than there can be, so this has `failed`), `gone` (the DVR no longer has it), `uploader` (it isn't answering), `busy`, `processing`, `signed_out`,
  `full`, `rate_limited`, `network`, `timeout`, `mismatch` (listed at the wrong size) or
  `unknown`. On a cancelled save, `unknown` means that it may still have reached Proton.

## `POST /api/saves`

JSON: `{"camera": 1, "start": TIME, "end": TIME}`, at most 15 minutes and within one
recording that the DVR lists. Answers with the job as above. Asking for the same range
again gives the same job, or revives it if it failed or was cancelled.

Refused with `{"error": CODE}`: 400 `bad_request`, 409 `not_listed`, 409 `already_waiting` (it lies
within a longer one that is not finished), 429 `queue_full` (100 are unfinished, or 40 that
were asked for on this device), 503 `not_set_up`, or 502 with one of the DVR's codes from the
first table. 500 `not_saved` is explained below.

## `POST /api/saves/{id}/retry` and `POST /api/saves/{id}/cancel`

Tries again at once, or gives up. Both answer with the job. Cancelling deletes nothing
from Proton Drive. Retrying one that is `saved` sends all of it again under the same name: a
file that is still in Proton Drive is left as it is, and one that is gone comes back.
Retrying a finished one can be refused like a new one.

## Changes that could not be written to disk

Removing devices, renaming, and the three requests about saves above wait until the change is on
disk. If that fails they answer 500 with `{"error": "not_saved"}`. **The change was made all
the same**, but may be undone when the viewer starts again, so load the state anew and say so.
`POST /logout` leads to `/login?unsaved` in that case.

## `GET /api/devices`

The signed-in devices, most recently used first. `created` and `last` are seconds since
1970, and `me` marks the one asking. Remove one with `POST /devices` and `id`, or all the
others with `others=1`, as a form. That needs a recent password: see below.

```json
[{ "id": "3f1c", "label": "Chrome on Android", "created": 1781000000, "last": 1781003600, "trusted": true, "me": true }]
```

## Changes that need a recent password

Removing a device and renaming a camera are refused with 403 and
`{"error": "password_needed"}` unless the web password was entered on this device in the
last 10 minutes. Signing in counts. Signing this device out never needs it.

`POST /api/password` with `{"password": "..."}` answers 204, or 403 `wrong_password`, or 429
`wait`. Each device has its own limit, of ten wrong ones and then two a minute, and that of the
sign-in page does not count here.

## `GET /api/health`

What the server already knows. Asking never starts a stream, a search or a login. Times
ending in `_ago`, and other lengths, are seconds. `null` means never or not known.

```json
{
  "version": "0.2.0", "build": "24578eaaeb46", "uptime": 86400, "ffmpeg": 1,
  "recorder": {
    "live": { "state": "ok", "ok_ago": 0, "error": null, "detail": null, "retry_in": null },
    "recordings": { "state": "trouble", "ok_ago": 900, "error": "lost", "detail": "...", "retry_in": 4 },
    "port": 9000, "playing": 0, "places": 3
  },
  "cameras": [
    {
      "id": 1, "name": "Garage", "state": "live", "watching": 1, "seen_ago": 0, "picture_ago": 12,
      "trouble": null, "trouble_ago": null,
      "streams": [
        { "quality": "HD", "viewers": 1, "running": 65, "last_video_ago": 0.1,
          "pictures_per_second": 15.0, "kilobits_per_second": 2048 }
      ]
    }
  ],
  "saves": { "proton": "connected", "waiting": 2, "needs_attention": 0, "oldest_ago": 300, "last_saved_ago": 7200 }
}
```

- `state` of a part of the recorder: `unknown` (not used since the start), `ok`, `connected`,
  `connecting` or `trouble`. `error` is one of the codes in the first table.
- `state` of a camera: `unknown`, `ok` (worked when last used), `starting`, `live` or `trouble`.
- The rates cover the last 10 s, and are `null` until there is enough to measure.

## `POST /api/cameras/{id}/name`

JSON: `{"name": "Garage"}`, at most 40 characters and without control characters or marks that
reorder text; 400 `bad_name` otherwise. An empty name goes back to the one in `.env`. Answers
with `id` and `name`. Saves that exist keep the name that they were asked for under, so no
file changes its name.

## `POST /api/cameras/{id}/restart`

Stops the camera's running streams, which their viewers then ask for again. Starts nothing if
none runs. Answers `{"restarted": 1}`.
