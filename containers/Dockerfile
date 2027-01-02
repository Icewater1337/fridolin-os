# Builds the program "containers", which is written in Blood (docs/CONTAINERS.md). Like the
# ordinary programs (image/Dockerfile) it is made in Docker on the build machine, and nothing
# of that ends up in the system but the finished program. The compiler is young: exactly
# this version, and no other one without all checks.
FROM --platform=$BUILDPLATFORM debian:trixie-slim AS tool
ARG BLOOD=0.0.30
ARG BUILDARCH
RUN dpkg --add-architecture amd64 && dpkg --add-architecture arm64 && apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends clang lld llvm musl-dev:arm64 musl-dev:amd64 ca-certificates curl >/dev/null
RUN set -eu; case "$BUILDARCH" in \
      amd64) a=x86_64; s=634709a5df3dcea0b6922ad6d48c426cfe92987f1457c4a13e678ab4915cf1ab ;; \
      arm64) a=arm64; s=db755c912a1de54152ba1cb7bebcc0cf7266356416df4f29e650df3bae96a387 ;; \
    esac; cd /tmp; f=blood-$BLOOD-linux-$a.tar.gz; \
    curl -fsSL --retry 5 --retry-all-errors -o blood.tar.gz https://github.com/anomalyco/blood/releases/download/v$BLOOD/$f; \
    echo "$s  blood.tar.gz" | sha256sum -c - >/dev/null; mkdir /blood; tar xzf blood.tar.gz -C /blood; rm blood.tar.gz

FROM tool AS made
ARG TARGETARCH
ENV BLOOD_OFFLINE=1
COPY *.blood /src/containers/
WORKDIR /src/containers
RUN --network=none /blood/blood check && /blood/blood test
RUN --network=none case "$TARGETARCH" in amd64) a=x86_64;; arm64) a=aarch64;; esac; /blood/blood build --target $a-unknown-linux-musl -o /containers

FROM scratch AS program
COPY --from=made /containers /
