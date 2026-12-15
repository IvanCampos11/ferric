# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM debian:bookworm-slim
# HTTPS to S3 buckets verifies against the system's CA certificates.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*
RUN useradd --system --uid 10001 --home-dir /var/lib/ferric ferric \
 && mkdir -p /var/lib/ferric \
 && chown ferric:ferric /var/lib/ferric
WORKDIR /opt/ferric
COPY --from=build /src/target/release/ferric /usr/local/bin/ferric
COPY templates ./templates
COPY static ./static

ENV FERRIC_DATA_DIR=/var/lib/ferric \
    FERRIC_HOST=0.0.0.0
USER ferric
EXPOSE 8080
VOLUME ["/var/lib/ferric"]
HEALTHCHECK --interval=30s --timeout=3s CMD ["/bin/bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/8080 && printf 'GET /health HTTP/1.0\\r\\n\\r\\n' >&3 && grep -q ok <&3"]
ENTRYPOINT ["ferric"]
CMD ["serve"]
