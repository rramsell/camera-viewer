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

# Proton's own command-line tool, from Proton, checked against the sums it publishes in
# https://proton.me/download/drive/cli/version.json. What the uploader makes of its texts
# was read in the source of this version, so check that again before changing it.
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS proton
ARG TARGETARCH
ARG PROTON_DRIVE_VERSION=0.9.0
ARG PROTON_DRIVE_SHA512_AMD64=3533025ba69ae112b64e3e01fbcc1ad0688136a4043f6cf6a72886967d85fdcd9ec235479c2e113171614be5225bfba93427509a05ca5aa6071d924fa7e91ca8
ARG PROTON_DRIVE_SHA512_ARM64=c8d5a6b174e57f06d05cb5483400b9963faf58e743b6b33706bb73ecff718047ffce6b439994255b94b5b226b90d2e91bef7418ec96c1c3f5d8bf39b6cd01321
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*
RUN case "$TARGETARCH" in \
      amd64) platform=linux-x64 sum="$PROTON_DRIVE_SHA512_AMD64" ;; \
      arm64) platform=linux-arm64 sum="$PROTON_DRIVE_SHA512_ARM64" ;; \
      *) echo "Proton has no tool for $TARGETARCH" >&2; exit 1 ;; \
    esac \
 && curl -fsSL -o /usr/local/bin/proton-drive \
      "https://proton.me/download/drive/cli/$PROTON_DRIVE_VERSION/$platform/proton-drive" \
 && echo "$sum  /usr/local/bin/proton-drive" | sha512sum -c - \
 && chmod 755 /usr/local/bin/proton-drive

# The only container that can use the Proton account. It never gets the DVR's or the
# site's password.
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS uploader
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates gnupg pass \
 && rm -rf /var/lib/apt/lists/*
COPY --from=proton /usr/local/bin/proton-drive /usr/local/bin/proton-drive
COPY --from=build /usr/local/bin/camera-viewer /usr/local/bin/camera-viewer
ENV HOME=/session \
    GNUPGHOME=/session/gnupg \
    PASSWORD_STORE_DIR=/session/pass \
    PROTON_DRIVE_CREDENTIALS_STORE=pass \
    PROTON_DRIVE_CACHE_DIR=/session/proton \
    PROTON_DRIVE_LOG_LEVEL=WARNING \
    SPOOL_DIR=/spool
RUN install -d -o 10001 -g 10001 -m 700 /session /spool
VOLUME /session
USER 10001:10001
ENTRYPOINT ["camera-viewer", "uploader"]

# The uploader's only way out, to Proton and nowhere else.
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS proxy
COPY --from=build /usr/local/bin/camera-viewer /usr/local/bin/camera-viewer
USER 10001:10001
ENTRYPOINT ["camera-viewer", "proxy"]

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS viewer
COPY --from=ffmpeg /usr/local/bin/ffmpeg /usr/local/bin/ffmpeg
COPY --from=build /usr/local/bin/camera-viewer /usr/local/bin/camera-viewer

ENV PORT=47654 DATA_DIR=/data SPOOL_DIR=/spool
EXPOSE 47654
# A new volume takes its owner from this directory.
RUN install -d -o 10001 -g 10001 -m 700 /data /spool
VOLUME /data
USER 10001:10001
ENTRYPOINT ["camera-viewer"]
