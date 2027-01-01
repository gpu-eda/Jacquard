# AMD ROCm CI runner

A self-hosted GitHub Actions runner on the **Raphael iGPU** (gfx1036, RDNA2)
integrated into `nvidia1.local`'s Ryzen 5 7600. It runs the `HIP Tests (ROCm
backend)` job (`runs-on: [self-hosted, amd, rocm]`). Why an APU, and why ROCm
reports it as gfx1030, is recorded in
[the AMD laptop backend spike](../../docs/architecture/decisions/spikes/amd-laptop-backend.md).

The packaging mirrors [`../blackwell-runner/`](../blackwell-runner/README.md):
one ephemeral container per job, registered org-level from a PAT. Read that
README for the security model and the PAT permissions; everything there applies
here.

## Images

Two layers, both built on the runner host:

- `Dockerfile` builds **`amd-bench`**: ROCm 7.2.4 (digest-pinned), Mesa RADV
  Vulkan, Rust, and `HSA_OVERRIDE_GFX_VERSION=10.3.0`.
- `Dockerfile.runner` builds **`amd-runner`** on top: the Actions runner and
  `entrypoint.sh`.

```sh
docker build -t amd-bench:latest ci/amd-runner
docker build -f ci/amd-runner/Dockerfile.runner -t amd-runner:latest ci/amd-runner
sudo systemctl restart amd-runner
```

These sources were recovered on 2026-10-20 from BuildKit build history after
the images were pruned. They had never been committed.

## Service

[`amd-runner.service`](amd-runner.service) is installed at
`/etc/systemd/system/amd-runner.service`, with the PAT
in `/etc/amd-runner/env` (same format as the Blackwell runner's). It passes the
GPU through with `--device /dev/kfd`, the DRI render and card nodes, and their
numeric groups, and runs with `seccomp=unconfined`, which ROCm needs.

## Lost updates

**This GPU loses writes when it has been idle for about 300 µs.** It powers part of itself down, and what kernels wrote that is still in its cache is
gone. The next launch misses those writes, and so does a copy to the host. It's a known fault of the GPU in Ryzen 7000 and 9000 processors:
[ROCm's issue](https://github.com/ROCm/rocm-systems/issues/13469), [the driver's](https://gitlab.freedesktop.org/drm/amd/-/issues/5923), and
[a proposed fix for HIP](https://github.com/ROCm/rocm-systems/pull/17936), which was still open on 2027-01-01.

Jacquard sets `AMD_OPT_FLUSH=0` when it finds this GPU (`src/sim/amd_idle.rs`), so that each launch writes its results to memory. That costs about 0.5 µs
a launch. Other HIP programs on this host need the setting too.

[`lost_updates.hip.cpp`](lost_updates.hip.cpp) shows the fault without Jacquard. Measured on this host on 2027-01-01, with ROCm 7.2.4:

| Wait after each launch | Launches that missed the last write | With `AMD_OPT_FLUSH=0` |
|---|---:|---:|
| None | 0 of 10,000 | |
| 100 µs | 8 of 10,000 | |
| 300 µs | 9,995 of 10,000 | 0 |
| 1 ms | 9,995 of 10,000 | 0 |

It made CI's HIP job fail now and then ([#287](https://github.com/gpu-eda/Jacquard/issues/287)), mostly beside other work, because busy CPUs delay the next launch.
Two measures against that are still in place: the HIP and Blackwell jobs take turns through the concurrency group `nvidia1-gpu`, and `--cpuset-cpus`
keeps the Blackwell runner off one core. A new job on this host needs the same group while it's there.

To run the test, with this directory mounted at `/hip` in an `amd-runner` container that has the GPU:

```sh
cd /tmp && hipcc -O2 --offload-arch=gfx1030 -x hip /hip/lost_updates.hip.cpp -o lost_updates
./lost_updates 1 1000
AMD_OPT_FLUSH=0 ./lost_updates 1 1000
```

## Host hygiene

[`../runner-host/`](../runner-host/) holds the weekly Docker prune that runs on
the same host. It prunes dangling images only, so it can never delete the
runner images: see the comment in `docker-prune.sh`.
