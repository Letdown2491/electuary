# The Electuary server. Build from the repository root:
#   docker build -f deploy/Dockerfile -t electuary .
FROM docker.io/library/rust:1-trixie AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p electuary-server

FROM docker.io/library/debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /data electuary \
    && mkdir /data && chown electuary /data
COPY --from=build /src/target/release/electuary /usr/local/bin/electuary
USER electuary
ENV ELECTUARY_DATA_DIR=/data \
    ELECTUARY_LISTEN=0.0.0.0:8750
VOLUME /data
EXPOSE 8750
ENTRYPOINT ["electuary"]
