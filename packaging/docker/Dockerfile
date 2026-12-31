FROM rust:1-alpine AS build
RUN apk add --no-cache build-base binutils
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY apps ./apps
COPY crates ./crates
RUN target="$(rustc -vV | sed -n 's/^host: //p')" && \
    RUSTFLAGS="-C target-feature=+crt-static" cargo build -j 4 --locked --release --target "$target" -p sc-server && \
    cp "target/$target/release/sc-server" /sc-server && \
    test "$(wc -c < /sc-server)" -lt 12582912 && \
    ! readelf -l /sc-server | grep -q INTERP
RUN mkdir -p /rootfs/data && chmod 0700 /rootfs/data && chown 65532:65532 /rootfs/data

FROM scratch
COPY --from=build /sc-server /sc-server
COPY --from=build /rootfs/ /
USER 65532:65532
ENV SC_SERVER_DIR=/data SC_LISTEN=0.0.0.0:8765
EXPOSE 8765
VOLUME ["/data"]
ENTRYPOINT ["/sc-server"]
