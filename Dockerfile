FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY plugins plugins
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/ratko /usr/local/bin/ratko
RUN mkdir /data && chown 10001:10001 /data
WORKDIR /data
USER 10001:10001
STOPSIGNAL SIGINT
ENTRYPOINT ["ratko"]
