# DistriLake TODO

I have a few ideas in mind. If you have any suggestions, feel free to reach out.

## Better Scheduling

- In addition to module weights $w(v)$, give each peer a priority $v(p)$. The current scheduler assumes all peers are identical, which does not fit asymmetric clusters.

## Increased Robustness

- Currently a single disconnected peer stops the whole build. Try reconnecting lost peers so the build can survive transient network changes.
- If a peer stays down, the cluster should update its peer list and continue with the remaining peers.

## Others

- Consider a dashboard to visualize the compilation process. This depends on the deployment environment (e.g. Kubernetes or Slurm) and would add implementation complexity.
- Add more examples for other platforms, with better Kubernetes and Slurm setup scripts and documentation.
