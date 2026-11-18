# mesh-node container. Build from the repository root:
#   docker build -f deploy/Dockerfile -t mesh-node .
#   docker run -d --name mesh-node -p 4001:4001/udp -p 4001:4001/tcp \
#     -v mesh-node:/data mesh-node --external /ip4/<public-ip>/udp/4001/quic-v1
FROM rust:1.89-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends perl make && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release -p mesh-node --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --home /data --shell /usr/sbin/nologin mesh \
    && mkdir -p /data && chown mesh:mesh /data
COPY --from=build /src/target/release/mesh-node /usr/local/bin/mesh-node
USER mesh
VOLUME ["/data"]
EXPOSE 4001/udp 4001/tcp
ENV MESH_NODE_DATA=/data MESH_NODE_PORT=4001 RUST_LOG=info,libp2p=warn
ENTRYPOINT ["/usr/local/bin/mesh-node"]
