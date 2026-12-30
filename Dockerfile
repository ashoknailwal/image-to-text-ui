FROM rust:1.88-alpine AS builder
RUN apk add --no-cache musl-dev gcc
WORKDIR /build

# Build dependencies in a cached layer before copying the real source.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && cargo build --release --locked && rm -rf src

COPY src ./src
RUN touch src/main.rs && cargo build --release --locked

# Stage 2: minimal runtime image
FROM alpine:3.20
RUN apk add --no-cache ca-certificates
WORKDIR /app

COPY --from=builder /build/target/release/image-to-text /app/image-to-text
COPY static /app/static

ENV PORT=8766 \
    OCR_BACKEND=auto \
    OCR_URL=http://host.docker.internal:11434 \
    OCR_MODEL=ggml-org/GLM-OCR-GGUF:Q8_0 \
    STATIC_DIR=/app/static \
    RUST_LOG=info

EXPOSE 8766
USER 65534:65534
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD wget -q -O /dev/null http://127.0.0.1:8766/api/health || exit 1
CMD ["/app/image-to-text"]
