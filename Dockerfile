# Static (musl) build: the binary runs on any Linux x86_64 (Ubuntu 18.04+ / Debian / CentOS).
#   docker build -t billinghub-acs .
#   docker run -d -p 7547:7547 -p 7557:7557 -p 3000:3000 -v bhacs:/data billinghub-acs
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release --bin billinghub-acs --bin cpe-sim

FROM alpine:3.20
RUN apk add --no-cache iputils tzdata && adduser -D -h /data bhacs && mkdir -p /data/files && chown -R bhacs /data
COPY --from=build /src/target/release/billinghub-acs /src/target/release/cpe-sim /usr/local/bin/
USER bhacs
ENV BH_DB_PATH=/data/acs.db BH_FILES_DIR=/data/files TZ=Asia/Jakarta
EXPOSE 7547 7557 3000 7567
VOLUME /data
ENTRYPOINT ["billinghub-acs"]
