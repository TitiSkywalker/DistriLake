# DistriLake image: Lean toolchain and the distrilake binary, nothing else.
#
# The Lean project, its DAG and w(v) are run inputs: deploy/scripts/stage.sh puts a copy of
# each on the node under /srv/distrilake/<run>/ before anything starts. They are not in the
# image, so image and run are independent and a Rust change is a push of 1.6 MB.
#
# The toolchain is unpacked from work/xfer/toolchain.tar into the build context as
# `toolchain/` (see deploy/scripts/build-image.sh); it is 2.9 GB, so it should move to a
# registry layer only when the image is shipped off this machine.
FROM ubuntu:24.04

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates libgmp10 \
 && apt-get clean && rm -rf /var/lib/apt/lists/*

COPY toolchain/ /opt/elan/toolchains/
ENV LEAN=/opt/elan/toolchains/leanprover--lean4---v4.34.0-rc2/bin/lean

COPY distrilake /usr/local/bin/distrilake
# `dlake` is the command name of theory/design.md; the Cargo binary keeps its old name
RUN ln -s /usr/local/bin/distrilake /usr/local/bin/dlake
ENTRYPOINT ["/usr/local/bin/dlake"]
