FROM node:lts-slim AS web-ui
WORKDIR /web-ui
COPY web-ui/package.json web-ui/package-lock.json ./
RUN npm ci
COPY web-ui/ ./
RUN npm run build

FROM rust:1-trixie AS build
WORKDIR /nmouse
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ src/
COPY --from=web-ui /web-ui/dist/ web-ui/dist/
RUN cargo build --release --locked --bin nmouse

FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /nmouse/target/release/nmouse /usr/local/bin/nmouse
COPY LICENSE /usr/share/doc/nmouse/LICENSE
RUN install -d -o nobody -g nogroup /data
USER nobody
ENV NMOUSE_DATA_DIR=/data
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["nmouse"]
