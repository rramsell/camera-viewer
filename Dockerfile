# syntax=docker/dockerfile:1
# Base images are pinned by digest; Dependabot proposes updates.
FROM rust:1-trixie@sha256:d8efef4176c256ac3b3a94cb964ce570e37906df5a818b4e8a0993a886b5932f AS build
WORKDIR /app

# The cargo registry and target directory live in BuildKit caches, so a change to
# Cargo.toml rebuilds only the crates that changed rather than every dependency.
COPY Cargo.toml Cargo.lock ./
COPY assets ./assets
COPY web ./web
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked \
 && cp target/release/camera-viewer /usr/local/bin/camera-viewer

# A static ffmpeg with only what the viewer uses: RTSP input for live view and raw
# H.264 for recordings, both copied into fragmented MP4, and one decoded, scaled JPEG
# for snapshots. Raw H.264 needs extract_extradata for the MP4 header and setts for times.
# Debian's ffmpeg package pulls in about 450 MB of libraries this never touches.
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS ffmpeg
ARG FFMPEG_VERSION=5.1.11
ARG FFMPEG_SHA256=e64f1d22416723f672da97db6f962d04e778f1826e46992d7ae10314d09ec999
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential ca-certificates curl nasm pkg-config xz-utils \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
RUN curl -fsSL -o ffmpeg.tar.xz "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz" \
 && echo "${FFMPEG_SHA256}  ffmpeg.tar.xz" | sha256sum -c - \
 && tar -xJf ffmpeg.tar.xz --strip-components=1 \
 && ./configure \
      --disable-everything --disable-autodetect --disable-doc --disable-debug \
      --disable-ffplay --disable-ffprobe --disable-shared --enable-static \
      --enable-network \
      --enable-protocol=tcp,udp,rtp,pipe,file \
      --enable-demuxer=rtsp,h264 \
      --enable-parser=h264,hevc \
      --enable-decoder=h264,hevc \
      --enable-encoder=mjpeg \
      --enable-muxer=mp4,image2,null \
      --enable-bsf=extract_extradata,setts \
      --enable-filter=scale,format,null \
 && make -j"$(nproc)" ffmpeg \
 && strip ffmpeg \
 && ./ffmpeg -hide_banner -demuxers | grep -qw rtsp \
 && ./ffmpeg -hide_banner -demuxers | grep -qw h264 \
 && ./ffmpeg -hide_banner -bsfs | grep -qw extract_extradata \
 && ./ffmpeg -hide_banner -bsfs | grep -qw setts \
 && ./ffmpeg -hide_banner -muxers | grep -qw mp4 \
 && ./ffmpeg -hide_banner -muxers | grep -qw image2 \
 && ./ffmpeg -hide_banner -decoders | grep -qw h264 \
 && ./ffmpeg -hide_banner -encoders | grep -qw mjpeg \
 && ./ffmpeg -hide_banner -filters | grep -qw scale \
 && ./ffmpeg -hide_banner -protocols | grep -qw pipe \
 && cp ffmpeg /usr/local/bin/ffmpeg

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
COPY --from=ffmpeg /usr/local/bin/ffmpeg /usr/local/bin/ffmpeg
COPY --from=build /usr/local/bin/camera-viewer /usr/local/bin/camera-viewer

ENV PORT=47654 DATA_DIR=/data
EXPOSE 47654
# A new volume takes its owner from this directory.
RUN install -d -o 10001 -g 10001 -m 700 /data
VOLUME /data
USER 10001:10001
ENTRYPOINT ["camera-viewer"]
