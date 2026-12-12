# === IronForge Dockerfile ===
# Multi-stage build: frontend (SvelteKit) + Rust builder + minimal runtime.
#
# Build:
#   docker build -t ironforge:latest .
#
# Run:
#   docker run -d -p 8080:8080 -p 2222:2222 \
#     -e IRONFORGE_JWT_SECRET=your-secret \
#     -v ironforge-data:/data \
#     ironforge:latest

# ── Stage 1: Frontend (SvelteKit SPA) ────────────────────────
FROM node:26-alpine AS frontend-builder
WORKDIR /build/web

# Cache pnpm deps
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
RUN npm install --global "$(node -p 'require("./package.json").packageManager')" \
    && pnpm install --frozen-lockfile --ignore-scripts

# Build the SPA (static adapter, output to ./build/)
COPY web/tsconfig.json web/vite.config.ts ./
COPY web/src/ ./src/
COPY web/static/ ./static/
RUN pnpm exec svelte-kit sync && pnpm run build
# Output: /build/web/build/ (static adapter with fallback: index.html)

# ── Stage 2: Rust builder ───────────────────────────────────
FROM rust:1.100.1-slim-bookworm AS rust-chef
WORKDIR /build
RUN cargo install cargo-chef --version 0.1.78 --locked

FROM rust-chef AS rust-planner
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
RUN cargo chef prepare --recipe-path recipe.json

FROM rust-chef AS rust-deps
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libsqlite3-dev \
    libssl-dev \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

# cargo-chef masks workspace package versions in the recipe. A release bump
# can reuse this layer when the third-party dependency graph is unchanged.
COPY --from=rust-planner /build/recipe.json recipe.json
RUN cargo chef cook --locked --release --recipe-path recipe.json \
    --bin ironforge --bin ironforge-runner --bin ironforge-mcp

FROM rust-deps AS builder
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
# Build metadata is specific to the final binaries.
ARG IRONFORGE_BUILD_COMMIT=""
ARG IRONFORGE_BUILD_DIRTY=""
ENV IRONFORGE_BUILD_COMMIT=$IRONFORGE_BUILD_COMMIT IRONFORGE_BUILD_DIRTY=$IRONFORGE_BUILD_DIRTY
RUN cargo build --locked --release --bin ironforge --bin ironforge-runner --bin ironforge-mcp

# ── Stage 3: Runtime ────────────────────────────────────────
FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    git \
    curl \
    libsqlite3-0 \
    openssh-client \
    && rm -rf /var/lib/apt/lists/*

# Create non-root user
RUN useradd --create-home --shell /bin/bash ironforge

# Copy binaries
COPY --from=builder /build/target/release/ironforge /usr/local/bin/ironforge
COPY --from=builder /build/target/release/ironforge-runner /usr/local/bin/ironforge-runner
COPY --from=builder /build/target/release/ironforge-mcp /usr/local/bin/ironforge-mcp

# Copy frontend static assets (served at web/build relative to WORKDIR)
COPY --from=frontend-builder /build/web/build /app/web/build

# Create data directories
RUN mkdir -p /data/repos /data/config /data/logs \
    && chown -R ironforge:ironforge /data /app

WORKDIR /app
USER ironforge

# Expose ports
EXPOSE 8080 2222

# Health check (uses ironforge's built-in /health endpoint)
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -f http://localhost:8080/health || exit 1

# Default command: serve with config via env vars.
# Set IRONFORGE_JWT_SECRET env var before running.
CMD ["ironforge", "serve", \
     "--repo-root", "/data/repos", \
     "--http-addr", "0.0.0.0:8080", \
     "--ssh-addr", "0.0.0.0:2222", \
     "--db-url", "sqlite:///data/ironforge.db?mode=rwc", \
     "--log-file", "/data/logs/ironforge.log"]
