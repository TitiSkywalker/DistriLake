# DistriLake worker/manager image: just the binary, perf, and a CA bundle.
#
# The heavy, read-only inputs are NOT in the image (the project's .lake/packages alone
# is 13 GB and the Lean toolchain 2.9 GB; each LXD VM has ~25 GB free). Pods mount them
# from the node instead:
#   /opt/elan/toolchains/leanprover--lean4---v4.34.0-rc2   ro   (the lean binary)
#   /opt/dl/packages                                        ro   (prebuilt dependency oleans)
# and copy the ~35 MB of project sources into a writable emptyDir at start.
# Keeping the image small means a rebuild after a Rust change is a push of a few MB.
FROM ubuntu:24.04

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
      linux-tools-6.8.0-151-generic \
 && apt-get clean && rm -rf /var/lib/apt/lists/* \
 && ln -sf /usr/lib/linux-tools/6.8.0-151-generic/perf /usr/local/bin/perf

COPY distrilake /usr/local/bin/distrilake
# Project sources (35 MB, from work/xfer/src.tar): a pod copies these into its writable
# workspace at start; the build outputs and the DAG do not belong in the image.
COPY project /project
# The DAG is generated from the import headers here, so every pod of one image carries the
# same /project/dag.json and the hello's DAG fingerprints always agree.
RUN /usr/local/bin/distrilake dag --root /project --out /project/dag.json
# w(v) is NOT baked in: there is no canonical COSTS.json yet (a `distrilake costs` run will
# produce it). Mount it at /inputs/costs.json, e.g. from a ConfigMap; every node of a run
# must get the same file.
ENTRYPOINT ["/usr/local/bin/distrilake"]
