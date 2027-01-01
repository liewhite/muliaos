# muliao 服务端（linux/amd64）。在哪种机器上都本机编译、交叉出 amd64，不走模拟。
# 在仓库根目录：docker buildx build -f deploy/server/Dockerfile --platform linux/amd64 -t muliao-server .
FROM --platform=$BUILDPLATFORM rust:1.97-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends gcc-x86-64-linux-gnu libc6-dev-amd64-cross \
 && rustup target add x86_64-unknown-linux-gnu
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
    cargo build --release --locked --target x86_64-unknown-linux-gnu -p muliao-server -p muliao-client \
 && install -D -s --strip-program=x86_64-linux-gnu-strip -t /out \
      target/x86_64-unknown-linux-gnu/release/muliao-server target/x86_64-unknown-linux-gnu/release/muliao-client

FROM --platform=$BUILDPLATFORM node:24-bookworm-slim AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci
COPY web .
RUN npm run build

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /out/muliao-server /usr/local/bin/muliao-server
COPY --from=web /web/dist /opt/muliao/web
ENTRYPOINT ["/usr/local/bin/muliao-server"]
CMD ["serve", "/etc/muliao/config.toml"]
