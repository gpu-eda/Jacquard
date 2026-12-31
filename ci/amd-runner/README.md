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

**This GPU sometimes loses writes when the host's CPUs are all busy.** A kernel
launch then misses what the launch before it wrote, or the host copies memory from
before the last launch. HIP results are wrong when that happens, and CI fails now
and then ([#287](https://github.com/gpu-eda/Jacquard/issues/287)).

It isn't caused by Jacquard. [`lost_updates.hip.cpp`](lost_updates.hip.cpp) is a
standalone HIP program that shows it. Each run below makes 8,000 launches, with
16 busy loops running on the 12-CPU host:

| Where the busy loops may run | Runs with a lost or late write |
|---|---|
| Any CPU | 17 of 200 |
| Any CPU but 5 and 11, one physical core | 1 of 200 |
| The same, with the test kept off that core too | 28 of 200 |
| Any CPU, but limited to 10 CPUs' worth of time | 28 of 80 |

On a quiet host, 1,600 runs had no failures (2026-12-31). So the two runners on this host take turns:

- **One GPU job at a time.** The HIP and Blackwell jobs in `test.yml` share the concurrency group `nvidia1-gpu`,
  with `queue: max` so that waiting jobs aren't cancelled. If the Blackwell runner is down, its waiting job
  holds up the HIP job too. A new job on this host needs the same group.
- **A free core.** `--cpuset-cpus` keeps the Blackwell runner off one core. This was tried alone first, and wasn't
  enough. Of the HIP jobs that overlapped a Blackwell job, 4 of 37 failed this way before the change, and 5 of 38 after it.

In CI the fault nearly always shows as a `flash_state.bin` that differs in one of the QSPI checkpoint tests, at edge 111 or
185. The host's copy is from before the last launch. The places repeat because a late copy only shows where the
last edge changed that state.

CI's QSPI tests, run again and again on this host, failed in 1 of 50 rounds beside the Blackwell suite and in 0 of 53 without it.
It isn't known what in that suite sets it off. Busy loops, large memory writes and short-lived processes on the same CPUs didn't, in 100 to
200 runs of the test program each.

None of these prevents it: waiting after every launch, `AMD_SERIALIZE_KERNEL=3`,
`AMD_SERIALIZE_COPY=3`, or code built for `gfx1036` and run without the override.
The cause isn't known. This GPU isn't on ROCm's supported list, and no other AMD
GPU has been tested.

Run the test again after a kernel, driver or ROCm update, with the CPUs loaded and no
CI job running. With this directory mounted at `/hip` in an `amd-runner` container
that has the GPU:

```sh
cd /tmp && hipcc -O2 --offload-arch=gfx1030 -x hip /hip/lost_updates.hip.cpp -o lost_updates
for i in $(seq 16); do timeout 60 sh -c 'while :; do :; done' & done
./lost_updates 100
```

## Host hygiene

[`../runner-host/`](../runner-host/) holds the weekly Docker prune that runs on
the same host. It prunes dangling images only, so it can never delete the
runner images: see the comment in `docker-prune.sh`.
