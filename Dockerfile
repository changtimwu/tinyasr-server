# syntax=docker/dockerfile:1

# TinyASR's code and weights, from one commit so that they match.
FROM scratch AS tinyasr
ARG TINYASR_COMMIT=82df8aaa266baacd80f54f80459028dd24e55b31
ADD https://github.com/dkaraush/tinyasr.git#${TINYASR_COMMIT} /

FROM rust:1-slim-trixie AS build
# Cargo.toml expects TinyASR in the folder beside the server's.
COPY --from=tinyasr /Cargo.toml /src/tinyasr/
COPY --from=tinyasr /src /src/tinyasr/src
WORKDIR /src/tinyasr-server
COPY . .
ARG TARGETARCH
# The licenses of the crates compiled in ask to be passed on with the binary.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=target-$TARGETARCH,target=/src/tinyasr-server/target \
    cargo build --release --locked \
    && cp target/release/tinyasr-server /usr/local/bin/ \
    && mkdir /licenses && cd /usr/local/cargo/registry/src/*/ \
    && find . -maxdepth 2 \( -iname 'license*' -o -iname 'copying*' -o -iname 'notice*' \) -type f -exec cp --parents {} /licenses/ \;

FROM debian:trixie-slim
# The logs and the ldconfig and font caches hold times, which would make this layer differ from build to build.
RUN apt-get update \
    && apt-get install -y --no-install-recommends curl ffmpeg \
    && rm -rf /var/lib/apt/lists/* /var/log/* /var/cache/ldconfig/aux-cache /var/cache/fontconfig/*
# Before anything that changes with the server, so that an update does not pull the weights again.
# Left out: a model that models.json does not list, and the paragraph splitter; the server uses neither.
COPY --from=tinyasr --exclude=en-fa.tzf.gz --exclude=tinypar.tpar.gz /models /models
COPY --from=tinyasr /models.json /models/
COPY --from=tinyasr /LICENSE /README.md /usr/share/doc/tinyasr/
COPY LICENSE THIRD_PARTY.md /usr/share/doc/tinyasr-server/
COPY --from=build /licenses /usr/share/doc/tinyasr-server/crates
COPY --from=build /usr/local/bin/tinyasr-server /usr/local/bin/

ARG VERSION=dev
LABEL org.opencontainers.image.source="https://github.com/changtimwu/tinyasr-server" \
      org.opencontainers.image.description="OpenAI-compatible transcription server for TinyASR, with the models for all languages. Offline, CPU only." \
      org.opencontainers.image.licenses="Apache-2.0 AND MIT AND GPL-2.0-or-later" \
      org.opencontainers.image.version="$VERSION"
ENV TINYASR_MODELS=/models TINYASR_LISTEN=0.0.0.0:8000
EXPOSE 8000
USER nobody
HEALTHCHECK --start-period=5s CMD curl -fsS http://127.0.0.1:8000/health || exit 1
ENTRYPOINT ["tinyasr-server"]
