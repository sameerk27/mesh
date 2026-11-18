# mesh-node container image. Build from the repository root:
#   docker build -f crates/mesh-node/Dockerfile -t mesh-node .
# Run (QUIC and TCP on 4001; state in the mesh-node volume):
#   docker run -d --name mesh-node -p 4001:4001/udp -p 4001:4001/tcp \
#     -v mesh-node:/data mesh-node --external /ip4/<PUBLIC_IP>/udp/4001/quic-v1

# Matches rust-version in the workspace Cargo.toml.
ARG RUST_VERSION=1.89
FROM rust:${RUST_VERSION}-bookworm AS build
WORKDIR /src
COPY . .
# SQLCipher and OpenSSL are vendored and protoc is bundled, so the stock
# image (gcc, make, perl) is all the build needs.
RUN cargo build --release --locked -p mesh-node \
 && cp target/release/mesh-node /usr/local/bin/mesh-node

FROM debian:bookworm-slim
RUN useradd --system --home-dir /data --shell /usr/sbin/nologin mesh \
 && mkdir -p /data && chown mesh:mesh /data
COPY --from=build /usr/local/bin/mesh-node /usr/local/bin/mesh-node
USER mesh
VOLUME ["/data"]
ENV MESH_NODE_DATA=/data MESH_NODE_PORT=4001 RUST_LOG=info,libp2p=warn
EXPOSE 4001/udp 4001/tcp
ENTRYPOINT ["/usr/local/bin/mesh-node"]
