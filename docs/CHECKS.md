# What proves each requirement

Every line of "Security requirements" and "Tests" in [PLAN.md](PLAN.md), with the test or
file that proves it. Rust tests run with `just check`, those in `e2e/tests` with `just e2e`,
and those in `e2e/containers` with `just containers`.

## Security requirements

| # | Requirement | Proof |
|---|---|---|
| 1 | Sign-in and origin on every route | `admin_tests::every_route_there_is_needs_a_sign_in_and_this_origin` reads the list of routes from `main.rs`, so a new one cannot be missed. Sockets: `tests::every_route_needs_a_sign_in`. The uploader's token: `uploader::tests::nothing_works_without_the_token` |
| 2 | Strict validation | `tests::bad_requests_never_reach_the_dvr`, `saves::tests::bad_requests_are_refused`, `admin_tests::names_are_checked_and_shown_at_once` (also bodies past the limit), `replay::tests::{ranges, messages_the_page_may_send}` |
| 3 | Content-Security-Policy and other headers | `tests::every_answer_has_the_security_headers`, also that no other site may embed anything; every browser test fails if the page breaks the policy or asks another host (`e2e/fixtures.mjs`). The referrer policy is `same-origin`, for the reason given in [SECURITY.md](../SECURITY.md) |
| 4 | No secrets in logs, errors or answers | `dvr::tests::errors_do_not_contain_credentials`, `stream::tests::{redact_removes_password, what_ffmpeg_says_is_made_fit_for_the_log}`, `ffmpeg::tests::{it_starts_and_is_told_no_secrets, nothing_else_starts_it}`, `setup::tests::the_file_is_private_before_anything_is_in_it` (Linux only), `admin_tests::looking_at_health_starts_nothing` (a real ffmpeg error with the address in it), `uploader::cli::tests::links_never_reach_the_log`, and "no secret is in any log" in `e2e/containers/run.mjs` |
| 5 | Lengths checked first, no panics | `dvr::wire::tests::{no_input_causes_a_panic, oversized_and_unknown_messages_are_refused_from_their_header, a_frame_cannot_grow_past_the_limit, a_frame_cannot_claim_more_fragments_than_fit_in_one}`, `mp4::tests::{rejects_corrupt_sizes, small_boxes_cannot_add_up_past_the_limit}`, `uploader::framing::tests::{random_bytes_do_no_harm, too_much_is_refused_before_it_arrives}` |
| 6 | Names and errors only as text | `pages::tests::{no_script_turns_text_into_markup_or_code, camera_names_cannot_end_the_config_block, text_from_outside_stays_on_one_line_of_the_log}`, "hostile names" in `e2e/tests/views.spec.mjs`, "a new name shows everywhere" in `e2e/tests/admin.spec.mjs` |
| 7 | Limits, released on disconnect | Connections: `tls::tests::{connections_past_the_limit_are_closed_until_one_ends, the_oldest_stranger_makes_room}`, `admin_tests::strangers_cannot_hold_every_connection`. Live viewers: `feed::tests::{feeds_share_by_camera_and_quality, one_device_cannot_take_every_place, stream_that_would_fill_memory_is_stopped}`. Playbacks: `tests::{two_viewers_at_once_and_no_more, leaving_or_signing_out_closes_everything, a_viewer_out_of_credit_costs_no_memory}`. Searches: `recordings::tests::{identical_searches_are_made_once, the_cache_is_bounded_and_drops_the_oldest}`. Saves: `saves::queue_tests::{the_queue_and_its_history_have_limits, one_device_cannot_fill_the_queue, a_save_within_one_that_is_waiting_is_refused}`, `saves::tests::{video_without_end_is_cut_at_the_end, a_save_has_a_limited_number_of_parts, a_recording_that_never_comes_does_not_hold_up_the_next}`. Playback without end: `tests::no_playback_goes_on_for_ever`, `dvr::tests::{a_dvr_slower_than_the_video_itself_is_given_up, reading_lets_others_have_a_turn}`. Passwords: `limit::tests`, `admin_tests::others_guessing_never_keeps_the_owner_from_removing_a_lost_phone`. Slow requests: `admin_tests::a_stranger_cannot_hold_a_connection_with_a_slow_body`. Processes: `replay::tests::dropping_ffmpeg_ends_it`, `pids_limit` in `compose.yaml` |
| 8 | Containers stay closed | `compose.yaml`; "each container has only its own secrets, and nothing it holds can get to a disk", "only the viewer reaches the uploader", "the uploader does not reach the Docker host, and does not start where it could" and "the uploader gets out only through the proxy, and only to Proton" in `e2e/containers/run.mjs`; `proxy::tests`, `uploader::enclosed::tests` |
| – | "Saved" and "signed out" are true | `saves::tests::{gaps_in_a_recording_are_not_hidden, many_short_gaps_are_not_hidden_either, a_finished_save_can_be_sent_again_under_the_same_name, a_save_that_is_not_on_disk_is_not_called_done}`, `admin_tests::a_change_that_is_not_on_disk_is_not_called_done`, "a save with gaps" in `e2e/tests/saves.spec.mjs` and "a change that cannot be written down" in `e2e/tests/admin.spec.mjs` |

## Kinds of tests

| Kind | Proof |
|---|---|
| Unit | `dvr::codec::tests`, `dvr::wire::tests`, `dvr::clock::tests` (leap days, clock changes), `recordings::tests`, `saves::queue_tests`; the pages' logic in six time zones in `e2e/unit` |
| Fake DVR | `dvr::tests` against `src/dvr/fake.rs`: refused login, drop mid-frame, stall, garbage, empty range, slow search, oversized lengths |
| Fake Proton CLI | `uploader::tests` and `saves::tests` with `examples/fake_proton.rs`: success, every error, hang, crash after upload, wrong size |
| Property and fuzz | `dvr::wire::tests::no_input_causes_a_panic`, `dvr::codec::tests::round_trips_at_every_length`, `uploader::framing::tests::random_bytes_do_no_harm`, `setup::tests::quote_round_trips_every_short_string` |
| Security | The table above; `dvr::wire::tests::only_the_five_listed_messages_exist`, `uploader::cli::tests::only_harmless_commands_exist`, `saves::queue_tests::file_names_are_safe_whatever_the_camera_is_called`, `uploader::framing::tests::names_that_could_mean_something_else_are_refused` |
| No footage left | `saves::tests` look at the data folder and the spool after each case; "is killed while uploading" in `e2e/containers/run.mjs` searches both volumes for video, and looks at both spools |
| Regression | `feed::tests`, `snapshot::tests`, `devices::tests`, `tests::leaving_or_signing_out_closes_everything`, `setup::tests::an_old_file_gets_a_token_and_a_new_one_keeps_it`, `e2e/tests/live.spec.mjs` |
| Browser | `e2e/tests` at 360x800, 390x844, 844x390 and 1280x800, dark and light, with axe |
| Live smoke | `dvr::live` and `tests::live_*`, ignored unless asked for |
| Dependencies | `just audit`, with the rules in `deny.toml`; also weekly in `.github/workflows/ci.yml`, with `just versions` for what the Dockerfile pins |

## Known only from reading, not from a test

- What Proton's tool says when the account is full or limits the rate. Its other answers were
  seen for real with version 0.9.0. Unknown texts are retried and shown as `unknown`.
- That nothing of a video can reach swap: `memswap_limit` equals `mem_limit`, which Docker
  enforces on Linux.
- That WSL writes no crash dump. The container test checks the limit that stops it. That a limit
  of 0 leaves a dump on the Windows disk and 1 does not was tried by hand, with a program
  that crashed on purpose.
