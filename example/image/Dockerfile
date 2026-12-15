# Runtime image for a DistriLake build: a base with the toolchain's system packages,
# the official Lean toolchain under /opt/lean, and the dlake binary.
#
# Build context: the extracted toolchain in toolchain/ and the dlake binary (the Cargo
# package builds it as `distrilake`; run it as `dlake`). scripts/build-toolchain-image.sh
# builds this image from chunked layers instead, which is what a registry that rejects
# multi-GB layers needs.
FROM ubuntu:24.04

RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates curl git python3 build-essential libgmp10 libgmp-dev libffi-dev \
      zlib1g-dev zstd \
 && rm -rf /var/lib/apt/lists/*

COPY toolchain/ /opt/lean/
COPY dlake /usr/local/bin/dlake
RUN chmod 755 /usr/local/bin/dlake && lean --version && dlake --version

ENV PATH=/opt/lean/bin:$PATH
USER 1000:1000
WORKDIR /workspace/src
