FROM node:lts-slim AS web-ui
WORKDIR /web-ui
COPY web-ui/package.json web-ui/package-lock.json ./
RUN npm ci
COPY web-ui/ ./
RUN npm run build

# The manifests without nmouse's own version, so that a release doesn't count as a change of the
# dependencies.
FROM debian:trixie-slim AS manifests
COPY Cargo.toml Cargo.lock /manifests/
RUN sed -i '/^name = "nmouse"$/{n;s/^version = .*/version = "0.0.0"/}' /manifests/*

FROM rust:1-trixie AS build
WORKDIR /nmouse
# only the dependencies, which take most of the time and rarely change
COPY --from=manifests /manifests/ ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --release --locked --bin nmouse \
    && rm -r src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ src/
COPY --from=web-ui /web-ui/dist/ web-ui/dist/
# cargo goes by the time of the files, which may be older than the build above
RUN touch build.rs src/main.rs src/lib.rs \
    && cargo build --release --locked --bin nmouse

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
