# syntax=docker/dockerfile:1
# Stand-ins for the DVR and for Proton's tool. Nothing here is part of the real images.
ARG UPLOADER=uploader
FROM rust:1-trixie@sha256:d8efef4176c256ac3b3a94cb964ce570e37906df5a818b4e8a0993a886b5932f AS build
WORKDIR /app
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --quiet --locked --example fake_proton \
 && cp target/debug/examples/fake_proton /usr/local/bin/ \
 && cargo test --quiet --locked --no-run --message-format=json \
  | grep -o '"executable":"[^"]*camera_viewer-[^"]*"' | cut -d'"' -f4 | tail -n1 \
  | xargs -I{} cp {} /usr/local/bin/tests

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS dvr
COPY --from=build /usr/local/bin/tests /usr/local/bin/tests
ENTRYPOINT ["tests", "e2e::fake_dvr", "--exact", "--ignored", "--nocapture"]

FROM $UPLOADER AS uploader
COPY --from=build /usr/local/bin/fake_proton /usr/local/bin/proton-drive
