// SPDX-License-Identifier: Apache-2.0
//! Keeps the GPU built into Ryzen 7000 and 9000 processors from losing writes.
//!
//! When that GPU has been idle for about 300 µs, it powers part of itself down, and loses what
//! kernels wrote that is still in its cache. HIP leaves writes there between launches. With
//! `AMD_OPT_FLUSH=0`, it has each launch write them to memory, for about 0.5 µs a launch.
//! See <https://github.com/ROCm/rocm-systems/issues/13469>.

use std::path::Path;

/// `gfx1036`, as the kernel driver writes it. `HSA_OVERRIDE_GFX_VERSION` doesn't change this.
const LOSES_WRITES: &str = "100306";
const SETTING: &str = "AMD_OPT_FLUSH";

/// Set `AMD_OPT_FLUSH=0` if this machine has such a GPU and the user hasn't set it. Call this
/// before the first use of HIP, and before starting threads.
pub fn keep_writes() {
    let nodes = Path::new("/sys/class/kfd/kfd/topology/nodes");
    if std::env::var_os(SETTING).is_none() && has_affected_gpu(nodes) {
        std::env::set_var(SETTING, "0");
        clilog::debug!("Set {SETTING}=0, because an idle gfx1036 GPU loses writes");
    }
}

fn has_affected_gpu(nodes: &Path) -> bool {
    let Ok(nodes) = nodes.read_dir() else {
        return false;
    };
    nodes.flatten().any(|node| {
        let properties = std::fs::read_to_string(node.path().join("properties"));
        properties.is_ok_and(|text| {
            text.lines()
                .any(|line| line.split_once(' ') == Some(("gfx_target_version", LOSES_WRITES)))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_gpu_among_the_nodes() {
        let dir = tempfile::tempdir().unwrap();
        let add = |node: &str, version: &str| {
            let node = dir.path().join(node);
            std::fs::create_dir(&node).unwrap();
            let text = format!("simd_count 4\ngfx_target_version {version}\ndevice_id 5710\n");
            std::fs::write(node.join("properties"), text).unwrap();
        };
        assert!(!has_affected_gpu(&dir.path().join("missing")));
        add("0", "0");
        add("1", "110000");
        assert!(!has_affected_gpu(dir.path()));
        add("2", "100306");
        assert!(has_affected_gpu(dir.path()));
    }
}
