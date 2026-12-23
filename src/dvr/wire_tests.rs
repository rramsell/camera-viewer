use super::super::clock::parse_time;
use super::super::fake::{self, at, packet, packets, record};
use super::super::testing::Random;
use super::*;

const ROUNDS: u64 = 3000;

fn login() -> Login {
    Login::new("viewer", "invented").unwrap()
}

fn every_request(login: &Login) -> [Request<'_>; 5] {
    let channel = Channel::of_camera(2).unwrap();
    let (start, end) = (at("2026-12-10T08:00:00"), at("2026-12-10T08:01:02"));
    [
        Request::Login(login),
        Request::Keepalive,
        Request::Search {
            channel,
            day: start.date(),
        },
        Request::OpenPlayback {
            session: SessionId(0x0102_0304),
            channel,
            start,
            end,
        },
        Request::MoreData,
    ]
}

fn opened(encoded: &Encoded) -> (Vec<u8>, Vec<u8>) {
    let bytes = encoded.bytes();
    assert_eq!(bytes[..2], [2, 0]);
    (unscramble(&bytes[2..16]), unscramble(&bytes[16..]))
}

#[test]
fn only_the_five_listed_messages_exist() {
    let login = login();
    let sent: Vec<_> = every_request(&login)
        .iter()
        .map(|r| {
            // No wildcard: a sixth message fails to compile here.
            match r {
                Request::Login(_)
                | Request::Keepalive
                | Request::Search { .. }
                | Request::OpenPlayback { .. }
                | Request::MoreData => {}
            }
            let (head, body) = opened(&r.encode(7));
            assert_eq!(u16_at(&head, 0), Some(0));
            assert_eq!(u32_at(&head, 6), Some(body.len() as u32));
            assert_eq!(u32_at(&head, 10), Some(7));
            (
                u16_at(&head, 2).unwrap(),
                u16_at(&head, 4).unwrap(),
                body.len(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            (0x1F, 0, 80),
            (0x20, 0, 0),
            (0x6F, 0x65, 136),
            (0x79, 0, 68),
            (0x7A, 0x79, 0)
        ]
    );
}

#[test]
fn request_bodies() {
    let login = login();
    let [log_in, _, search, play, _] = every_request(&login);
    let (_, body) = opened(&log_in.encode(1));
    assert_eq!(&body[..8], b"viewer\0\0");
    assert_eq!(&body[36..46], b"invented\0\0");
    assert_eq!(body[72..], [0, 0, 0, 0, 1, 0, 0, 2]);

    let (_, body) = opened(&search.encode(1));
    let year = [0xEA, 0x07];
    assert_eq!(body[..4], [1, 0, 0, 0], "camera 2 is channel 1");
    assert_eq!(body[4..12], [year[0], year[1], 12, 10, 0, 0, 0, 0]);
    assert_eq!(body[12..20], [year[0], year[1], 12, 10, 23, 59, 59, 0]);
    assert_eq!(body[20..24], [0xFF; 4]);
    assert!(body[24..].iter().all(|&b| b == 0));

    let (_, body) = opened(&play.encode(1));
    assert_eq!(body[..12], [4, 3, 2, 1, 1, 0, 0, 0, 255, 255, 255, 255]);
    assert_eq!(body[12..20], [year[0], year[1], 12, 10, 8, 0, 0, 0]);
    assert_eq!(body[20..28], [year[0], year[1], 12, 10, 8, 1, 2, 0]);
}

#[test]
fn credentials_that_do_not_fit_are_refused() {
    let (fits, long) = ("x".repeat(36), "é".repeat(19));
    assert!(Login::new(&fits, &fits).is_some());
    assert!(Login::new(&long, "a").is_none());
    assert!(Login::new("a", &long).is_none());
    assert!(Channel::of_camera(0).is_none());
}

fn messages(data: &[u8], random: &mut Random) -> Result<Vec<(Message, bool)>, &'static str> {
    let mut decoder = MessageDecoder::default();
    let (mut out, mut error) = (Vec::new(), None);
    random.in_pieces(data, |piece| {
        decoder.buffer().extend_from_slice(piece);
        while error.is_none() {
            match decoder.next_message() {
                Ok(Some(m)) => {
                    let kept = m.body().is_some();
                    out.push((m, kept));
                }
                Ok(None) => break,
                Err(e) => error = Some(e),
            }
        }
        assert!(decoder.buf.len() <= MAX_KEPT_BODY + HEADER + 5000);
    });
    error.map_or(Ok(out), Err)
}

#[test]
fn messages_are_split_however_they_arrive() {
    let mut random = Random::new(2);
    let mut extended = reply(5, 0x6F, 2, b"with an extension");
    extended[0] = 2 | 3 << 2;
    extended.splice(16..16, [9; 12]);
    let large = reply(0, 0x33, 3, &vec![1; MAX_KEPT_BODY + 1]);
    let stream = [
        reply(0, 0x20, 1, b""),
        extended,
        large,
        plain_reply(0, 0x20, 4, b"x"),
    ]
    .concat();
    for _ in 0..5 {
        let got = messages(&stream, &mut random).unwrap();
        let heads: Vec<_> = got
            .iter()
            .map(|(m, kept)| (m.ack, m.kind, m.sequence, *kept))
            .collect();
        assert_eq!(
            heads,
            [
                (0, 0x20, 1, true),
                (5, 0x6F, 2, true),
                (0, 0x33, 3, false),
                (0, 0x20, 4, true)
            ]
        );
        assert_eq!(got[1].0.body().unwrap(), b"with an extension");
        assert_eq!(got[3].0.body().unwrap(), b"x");
    }
}

#[test]
fn oversized_and_unknown_messages_are_refused_from_their_header() {
    let mut random = Random::new(3);
    let mut head = vec![0; 6];
    head.extend((MAX_BODY as u32 + 1).to_le_bytes());
    head.extend([0; 4]);
    let mut data = vec![2, 0];
    data.extend(scramble(&head));
    assert!(messages(&data, &mut random).is_err());
    data[0] = 1;
    assert!(messages(&data, &mut random).is_err());
}

#[test]
fn search_replies() {
    let (a, b) = (at("2026-12-10T09:00:00"), at("2026-12-10T09:00:30"));
    let (c, d) = (at("2026-12-10T08:00:00"), at("2026-12-10T08:10:00"));
    let good = [record(a, b, 7), record(c, d, 8)].concat();
    let list = recordings(&good).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!((list[0].start, list[0].end, list[0].size), (c, d, 8));
    assert_eq!(list[1].size, 7);

    // Impossible times are left out, and so is a record cut short.
    let mut bad = record(a, b, 1);
    bad[6] = 13;
    let backwards = record(b, a, 1);
    let mixed = [bad.clone(), good.clone(), backwards, vec![200, 0, 0, 0, 1]].concat();
    assert_eq!(recordings(&mixed).unwrap(), list);

    assert_eq!(recordings(b"").unwrap(), []);
    // "Nothing I can read" must not turn into "no recordings".
    assert!(recordings(&bad).is_err());
    assert!(recordings(&[0; 4]).is_err());
    assert!(recordings(b"x").is_err());
}

#[test]
fn only_a_clear_answer_counts_as_no_recordings() {
    let answer = |bytes: Vec<u8>| {
        let mut decoder = MessageDecoder::default();
        decoder.buffer().extend_from_slice(&bytes);
        search_result(&decoder.next_message().unwrap().unwrap())
    };
    for encode in [reply, plain_reply] {
        let found = record(at("2026-12-10T09:00:00"), at("2026-12-10T09:00:30"), 7);
        assert_eq!(answer(encode(0, SEARCH, 1, &found)).unwrap().len(), 1);
        assert_eq!(answer(encode(0, SEARCH, 1, b"")), Ok(vec![]));
        assert_eq!(answer(encode(1, SEARCH, 1, b"")), Ok(vec![]));
        assert!(answer(encode(1, SEARCH, 1, &found)).is_err());
        assert!(answer(encode(0, SEARCH, 1, &[0; 28])).is_err());
        for code in [2, 3, 50, u16::MAX] {
            assert_eq!(
                answer(encode(code, SEARCH, 1, b"")),
                Err(DvrError::Refused(code))
            );
        }
    }
    let long = vec![0; MAX_KEPT_BODY + 1];
    assert!(answer(reply(0, SEARCH, 1, &long)).is_err());
}

fn joined(data: &[u8], random: &mut Random) -> (Vec<Bytes>, bool) {
    let (mut decoder, mut assembler) = (PacketDecoder::default(), Assembler::default());
    let (mut out, mut ended) = (Vec::new(), false);
    random.in_pieces(data, |piece| {
        decoder.buffer().extend_from_slice(piece);
        while let Some(p) = decoder.next_packet() {
            match p {
                Packet::End => ended = true,
                Packet::Other => {}
                Packet::Fragment(f) => out.extend(assembler.add(&f).ok().flatten()),
            }
        }
        assert!(decoder.buf.len() < 65_536 + 5000);
        assert!(assembler.bytes <= MAX_FRAME);
    });
    (out, ended)
}

#[test]
fn packets_are_joined_however_they_arrive() {
    let mut random = Random::new(4);
    let frames: Vec<Vec<u8>> = [1, 1400, 1401, 9000].map(|n| random.bytes(n)).to_vec();
    let mut stream = Vec::new();
    for f in &frames {
        stream.extend(packets(f));
        stream.extend(packet(0, 0, 0, 0, b"to be ignored"));
    }
    stream.extend(fake::end_marker());
    for _ in 0..20 {
        let (got, ended) = joined(&stream, &mut random);
        assert_eq!(got, frames);
        assert!(ended);
    }
}

#[test]
fn fragments_out_of_order_repeated_or_abandoned() {
    let mut a = Assembler::default();
    let mut add = |frame, count, index, payload: &'static [u8]| {
        a.add(&Fragment {
            frame,
            count,
            index,
            payload: Bytes::from_static(payload),
        })
        .unwrap()
    };
    assert_eq!(add(9, 3, 2, b"c"), None);
    assert_eq!(add(9, 3, 0, b"a"), None);
    assert_eq!(add(9, 3, 2, b"x"), None, "repeated");
    assert_eq!(add(9, 3, 3, b"x"), None, "no such place");
    assert_eq!(add(9, 3, 1, b"b").unwrap(), "abc");

    // A new first fragment, frame or count abandons the frame in progress.
    assert_eq!(add(9, 3, 0, b"old"), None);
    assert_eq!(add(9, 3, 0, b"new"), None);
    assert_eq!(add(9, 3, 1, b"-"), None);
    assert_eq!(add(9, 3, 2, b"1").unwrap(), "new-1");
    assert_eq!(add(9, 3, 0, b"old"), None);
    assert_eq!(add(8, 2, 0, b"n"), None);
    assert_eq!(add(8, 2, 1, b"2").unwrap(), "n2");
}

#[test]
fn a_frame_cannot_grow_past_the_limit() {
    let payload = Bytes::from(vec![0; 65_535]);
    let mut a = Assembler::default();
    let failed_at = (0..MAX_FRAGMENTS).find(|&index| {
        let f = Fragment {
            frame: 10,
            count: MAX_FRAGMENTS,
            index,
            payload: payload.clone(),
        };
        a.add(&f).is_err()
    });
    assert_eq!(usize::from(failed_at.unwrap()), MAX_FRAME / 65_535);
    assert_eq!(a.bytes, 0);
}

#[test]
fn a_frame_cannot_claim_more_fragments_than_fit_in_one() {
    let (mut a, payload) = (Assembler::default(), Bytes::from_static(b"x"));
    let mut add = |count, index| {
        let payload = payload.clone();
        a.add(&Fragment {
            frame: 1,
            count,
            index,
            payload,
        })
    };
    assert!(add(MAX_FRAGMENTS, 0).is_ok());
    for count in [MAX_FRAGMENTS + 1, u16::MAX] {
        assert!(add(count, 0).is_err(), "{count}");
    }
    // Nor does the claim alone take any memory.
    add(MAX_FRAGMENTS, MAX_FRAGMENTS - 1).unwrap();
    assert_eq!((a.parts.len(), a.bytes), (1, 1));
}

#[test]
fn frames() {
    let picture = |n| Bytes::from(fake::frame(n, 1234, &fake::h264::picture(n, 0)));
    let key = Frame::parse(&picture(0)).unwrap();
    assert!(key.key);
    assert_eq!(key.time, 1234);
    assert_eq!(key.data, fake::h264::picture(0, 0));
    assert_eq!(key.codec().unwrap(), "avc1.42C01E");
    let other = Frame::parse(&picture(1)).unwrap();
    assert!(!other.key);
    assert_eq!(other.codec(), None);

    // The NAL type is believed over the header, which decides only without one.
    let mut lying = picture(1).to_vec();
    lying[4] = b'I';
    assert!(!Frame::parse(&lying.into()).unwrap().key);
    let bare = Bytes::from(fake::frame(0, 0, &[0, 0, 1, 9, 9]));
    assert!(Frame::parse(&bare).unwrap().key);

    for (at, value) in [(0, b'X'), (15, 1), (43, 7)] {
        let mut bad = picture(0).to_vec();
        bad[at] = value;
        assert!(Frame::parse(&bad.into()).is_none(), "byte {at}");
    }
}

#[test]
fn nal_units_are_found() {
    let units = |d: &'static [u8]| nal_units(d).collect::<Vec<_>>();
    assert_eq!(units(&[0, 0, 1, 5, 6, 0, 0, 1, 7]), [&[5, 6][..], &[7]]);
    assert_eq!(units(&[0, 0, 1, 0, 0, 1]), [b"", b""]);
    assert_eq!(units(&[1, 2, 3]).len(), 0);
    assert_eq!(units(&[]).len(), 0);
}

/// Every parser, on noise and on damaged copies of valid input. `messages` and
/// `joined` also check that buffers stay within their limits.
#[test]
fn no_input_causes_a_panic() {
    let video: Vec<u8> = (0..3)
        .flat_map(|n| packets(&fake::frame(n, 99, &fake::h264::picture(n, 0))))
        .chain(fake::end_marker())
        .collect();
    let (a, b) = (at("2026-12-10T09:00:00"), at("2026-12-10T09:00:30"));
    let list = [record(a, b, 7), record(a, b, 8), record(a, b, 9)].concat();
    let replies = [reply(0, 0x6F, 1, &list), reply(3, 0x1F, 2, &[1; 0xA4])].concat();
    let whole = fake::frame(0, 99, &fake::h264::picture(0, 0));

    for seed in 0..ROUNDS {
        let random = &mut Random::new(seed);
        let len = random.below(3000);
        let noise = random.bytes(len);
        let damaged = |random: &mut Random, valid: &[u8]| match random.below(3) {
            0 => noise.clone(),
            _ => random.damaged(valid),
        };

        let input = damaged(random, &replies);
        for (m, _) in messages(&input, random).unwrap_or_default() {
            let body = m.body().unwrap_or_default();
            let _ = (recordings(&body), session_id(&body).is_some());
        }
        let input = damaged(random, &list);
        for r in recordings(&input).unwrap_or_default() {
            assert!(r.start <= r.end);
        }
        let input = damaged(random, &video);
        for frame in joined(&input, random).0 {
            let _ = Frame::parse(&frame).map(|f| f.codec());
        }
        let input = damaged(random, &whole);
        let _ = Frame::parse(&input.clone().into()).map(|f| f.codec());
        let total: usize = nal_units(&input).map(<[u8]>::len).sum();
        assert!(total <= input.len());
        let _ = parse_time(&String::from_utf8_lossy(&noise));
    }
}
