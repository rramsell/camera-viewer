# DVR recorded-playback protocol (TCP 9000)

An interoperability description of the parts of the RaySharp client protocol this
project uses, written so that the client can be implemented from this file alone.
**Do not copy or consult the source of AGPL projects that implement this protocol**;
this repository is MIT licensed.

Items marked **(verified)** were confirmed on the target DVR on 2026-12-23. All
integers are little-endian. Treat every byte received as untrusted input.

## Allowed messages

The client may send only these five messages. The protocol also carries settings,
reboot, format and firmware commands. Never send, probe for or guess at others.

| Type   | Sub    | Purpose                | Connection |
|--------|--------|------------------------|------------|
| `0x1F` | `0`    | Log in                 | main       |
| `0x20` | `0`    | Keepalive (empty body) | main       |
| `0x6F` | `0x65` | Search one day         | main       |
| `0x79` | `0`    | Open playback          | playback   |
| `0x7A` | `0x79` | Request data (empty)   | playback   |

## Message framing

A 16-byte header, optional extension bytes, then the body:

| Offset | Type | Field                                                            |
|--------|------|------------------------------------------------------------------|
| 0      | u8   | low 2 bits: mode (always send 2, accept 0 and 2); high 6 bits: extension length in 4-byte words |
| 1      | u8   | 0                                                                |
| 2      | u16  | ack: 0 in requests; in replies 0 is success, otherwise an error  |
| 4      | u16  | type                                                             |
| 6      | u16  | sub                                                              |
| 8      | u32  | body length, without the extension                               |
| 12     | u32  | sequence, starting at 1 on each connection and rising by 1 per message sent |

**Mode 0 is not scrambled at all**: header and body are plain. The DVR answers every
search in mode 0, although the request was in mode 2 **(verified)**. Reject modes 1 and 3.

In mode 2, header bytes 2..16 (14 bytes) and the body are each scrambled separately
with the permutation below. A body of 0 or 1 bytes is not scrambled. Bytes 0 and 1
and the extension never are. Read and discard extension bytes.

A reply has the request's type and sequence. Other messages arrive unasked on the
main connection; ignore those that match no pending request. Reject body lengths
over 16 MiB before allocating.

### Scrambling

A keyless bit permutation. It hides nothing: **treat the login as plain text on the LAN.**

View the `n`-byte buffer (`n >= 2`) as `N = 8n` bits, most significant bit of each
byte first. Put positions `0..N` in a circle and start counting at position 2.
Repeatedly count three surviving positions (the current one is "1") and remove the
third; counting resumes at the next survivor. The order of removal is `src`:

- scramble: `out[j] = in[src[j]]`
- unscramble: `out[src[j]] = in[j]`

For `n = 2`, `src = 4 7 10 13 0 3 8 12 1 6 14 5 15 11 2 9`.

Removing elements singly from an array is quadratic. Work one lap at a time instead:
after rotating the start to index 0, each lap removes indices 2, 5, 8, ... and the
`len % 3` tail elements move to the front for the next lap. With one or two left,
append them in order.

Test vectors (hex, or SHA-256 of the output where byte `i` of the input is `i*7 mod 256`):

| n    | Input                          | Scrambled                                                          |
|------|--------------------------------|--------------------------------------------------------------------|
| 2    | `0102`                         | `4020`                                                             |
| 3    | `010203`                       | `422800`                                                           |
| 14   | `0102030405060708090a0b0c0d0e` | `42124080d0048940087048e11019`                                     |
| 24   | bytes `01`..`18`               | `42124080d20654142852214c0c020038840324cf84260238`                 |
| 80   | `i*7 mod 256`                  | sha256 `879b3ec67011f7462082c54cc13e0274cf61e0552383ac25547ca4b9736500cb` |
| 136  | `i*7 mod 256`                  | sha256 `cd981c841bf265d7a275377a5b7104d3aa67c141919903af2e88861086a70284` |
| 1000 | `i*7 mod 256`                  | sha256 `e368961742df85649ccca391c30ad2192df4ab23f294e7efb1093eec9ed15942` |

## Time

Eight bytes: u16 year, then u8 month, day, hour, minute, second, and a zero byte.
Times are the **DVR's local wall clock with no time zone**. Keep them zoneless.

## Main connection (verified)

**Login body**, 80 bytes: username (36, NUL padded), password (36, NUL padded),
u32 `0`, u32 `0x02000001`. Refuse to send a username or password over 36 bytes.
The reply body is at least `0xA4` bytes (1232 on the target DVR); the u32 at `0xA0` is the session id.
The session id is a secret: never log it.

Login ack codes: 3 or 10 already logged in, 11 no such user, 12 or 18 wrong password,
13 address filtered, 14 user disabled, 15 password must be changed, 50 no permission,
66 too many users. After a refusal wait 15 minutes before another attempt (1 minute
for 66), so that the account is not locked. Space other logins at least 5 s apart.

**Keepalive**: every 3 s. Drop the connection if nothing arrives for 15 s.

**Search body**, 136 bytes, zero padded: u32 channel (**0-based**: camera 1 is 0),
start time, end time, u32 `0xFFFFFFFF` (every recording type). Use 00:00:00 to
23:59:59 of one day.

The reply is a list of records. Each is a u32 record length (at least 28, including
itself), start time at 4, end time at 12, and u32 size in bytes at 24. Step by the
record length; stop at a length under 28 or past the end. Skip records with impossible
times.

**No recordings is ack 1 with an empty body**, not ack 0. This was the answer for every
day that had to be empty (tomorrow, 400 days ahead, over five years back), and never for a
day with recordings in 80 searches repeated during two playbacks. A channel that does not
exist gives ack 50. Ack 0 with an empty body was never seen, but can only mean the same.
Treat every other ack, and a body with no readable record, as a failed search. Whether the
DVR also uses ack 1 for some internal failure cannot be ruled out from outside.

## Playback connection (verified)

One TCP connection per playback; the main connection must stay logged in meanwhile.

1. Send `0x79` with a 68-byte zero-padded body: u32 session id, u32 channel (0-based),
   u32 `0xFFFFFFFF`, start time, end time.
2. Read one framed reply; ack 0 is success.
3. Send `0x7A`/`0x79` with no body.
4. Read data packets until the end marker.

**Data packets** are not scrambled. A 12-byte header: u8 b0, u8 flags, u16 count,
u32 frame number, u16 index, u16 payload length; then `b0 & 0xFC` extension bytes to
discard; then the payload.

- `(b0 & 3) == 2` with count 0: an interleaved 16-byte control message. Discard 4 more bytes.
- count 0 with flags `0x02`: end of the recording.
- count 0 otherwise: ignore.
- Else: fragment `index` of `count` of one frame. Join fragments in index order. Ignore
  `index >= count`. Start afresh when frame number or count changes, or index 0 repeats.
  Bound the buffered total to 16 MiB whatever the headers claim.

The u32 at 4 goes up by one with each frame. It was first taken for a size, and says nothing
about one. In 3,085 frames of three cameras (`live_fragments`) every fragment but the last
of a frame had 1400 bytes, and the largest frame had 272. So more than 11,984 cannot belong
to a frame of 16 MiB and are refused.

If nothing arrives for 2 s, send the data request again; give up after 4 in a row.

**A joined frame** is a 40-byte header then H.264 Annex B:

| Offset | Type | Field                                                       |
|--------|------|-------------------------------------------------------------|
| 0      | 4    | `RSFm`; skip frames that start otherwise                    |
| 4      | u8   | `0x49` (`I`) keyframe or `0x50` (`P`); seen, prefer NAL types |
| 8      | u32  | frame counter                                               |
| 12     | u32  | payload length                                              |
| 16     | u64  | timestamp in microseconds: DVR local time encoded as if UTC |
| 32     | u16  | width                                                       |
| 34     | u16  | height                                                      |

Skip payloads that do not begin with an Annex B start code.

## Measured behaviour (verified)

- Video is H.264 High, 1920x1080, 15 fps, about 4.2 Mbit/s, one keyframe a second.
  Keyframes carry SPS and PPS.
- Frame timestamps are uneven, 33, 66 or 100 ms apart, so only their average gives the
  frame rate. The codec string is `avc1.64002A`.
- A day search averages 135 ms per camera (worst 1.1 s); later runs had a median of 26 to
  149 ms. A month of three cameras took 10.3 s.
- First frame arrives about 0.3 s after opening. Opening at a time inside a recording
  works, so a seek is a reopen at the new time. The first frame is the keyframe at or just
  after that time, and frames are identical in every playback, timestamps included.
- Data arrives at two to five times real time. Three playbacks at once work.
- A range with no recording is accepted and ends at once with no frames.
- Recordings are motion triggered: seconds to minutes long, some days with none.

- **Not reading for a long time is harmless.** With three playbacks paused for 45, 120 and
  280 s, each carried on at the very next frame and ended normally. Longer was not tried.
- Two logins with the same user at once work.
- In 12 playbacks of whole recordings and parts of them, 1 to 80 s long, the first frame
  was 0.22 to 0.34 s after the start asked for, the last one 0.94 to 0.99 s *after* the end
  asked for, and no gap was over 100 ms. A save checks what it got against this.

**Still unknown**: how many logins or playbacks are allowed beyond those, and whether a
recording still being written is listed and can be played.
