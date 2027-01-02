use super::*;

fn unique_test_dir(prefix: &str) -> std::path::PathBuf {
    let uniq = format!(
        "{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    std::env::temp_dir().join(uniq)
}

#[test]
fn enumerate_task_tids_reads_numeric_entries_and_falls_back_to_pid() {
    let root = unique_test_dir("peerparty-tids-test");

    // Unreadable/missing `/proc/<pid>/task` falls back to `[pid]`.
    assert_eq!(enumerate_task_tids_in(&root, 4242), vec![4242]);

    // Empty task directory also falls back to `[pid]`.
    let empty_task = root.join("5000").join("task");
    std::fs::create_dir_all(&empty_task).expect("create empty task dir");
    assert_eq!(enumerate_task_tids_in(&root, 5000), vec![5000]);

    // Numeric TIDs are returned sorted; non-numeric and zero entries are ignored.
    let task_dir = root.join("1234").join("task");
    for name in ["1234", "1240", "1236", "0", "not-a-tid"] {
        std::fs::create_dir_all(task_dir.join(name)).expect("create tid entry");
    }
    assert_eq!(enumerate_task_tids_in(&root, 1234), vec![1234, 1236, 1240]);

    #[cfg(target_os = "linux")]
    {
        let self_pid = std::process::id();
        let live_tids = super::live::enumerate_task_tids(self_pid);
        assert!(
            live_tids.contains(&self_pid),
            "live /proc/{self_pid}/task should include main thread TID"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cached_drm_sysfs_discovers_once_and_reads_cached_paths() {
    let root = unique_test_dir("peerparty-sysfs-test");
    let dev = root.join("card0").join("device");
    let hwmon = dev.join("hwmon").join("hwmon0");
    std::fs::create_dir_all(&hwmon).expect("create fake sysfs tree");
    // Connector entry should be skipped during card discovery.
    std::fs::create_dir_all(root.join("card0-DP-1")).expect("create connector dir");

    let mib = 1024u64 * 1024;
    std::fs::write(dev.join("mem_info_vram_used"), (2048 * mib).to_string()).unwrap();
    std::fs::write(dev.join("mem_info_vram_total"), (8192 * mib).to_string()).unwrap();
    std::fs::write(dev.join("gpu_busy_percent"), "42\n").unwrap();
    std::fs::write(dev.join("product_name"), "Mock Radeon RX\n").unwrap();
    std::fs::write(hwmon.join("temp1_input"), "63500\n").unwrap();
    std::fs::write(hwmon.join("power1_average"), "14500000\n").unwrap();

    let cached = discover_drm_sysfs_in(&root).expect("discover card0");
    assert_eq!(cached.gpu_name.as_deref(), Some("Mock Radeon RX"));
    assert!(cached.gpu_busy.is_some());
    assert!(cached.temp_input.is_some());
    assert!(cached.power_input.is_some());

    let (s1, stale1) = read_cached_drm_sysfs(&cached);
    assert!(!stale1);
    assert_eq!(s1.gpu_name, "Mock Radeon RX");
    assert_eq!(s1.vram_used_mib, 2048);
    assert_eq!(s1.vram_budget_mib, 8192);
    assert_eq!(s1.gpu_pct, Some(42.0));
    assert_eq!(s1.gpu_temp_c, Some(63.5));
    assert_eq!(s1.gpu_power_w, Some(14.5));

    // Subsequent reads pick up updated values directly via cached paths.
    std::fs::write(dev.join("gpu_busy_percent"), "77\n").unwrap();
    std::fs::write(hwmon.join("temp1_input"), "71000\n").unwrap();
    let (s2, stale2) = read_cached_drm_sysfs(&cached);
    assert!(!stale2);
    assert_eq!(s2.gpu_pct, Some(77.0));
    assert_eq!(s2.gpu_temp_c, Some(71.0));

    // Renumbering hwmon0 -> hwmon1 flags the cache stale so re-discovery picks up hwmon1.
    std::fs::remove_dir_all(&hwmon).unwrap();
    let hwmon1 = dev.join("hwmon").join("hwmon1");
    std::fs::create_dir_all(&hwmon1).unwrap();
    std::fs::write(hwmon1.join("temp1_input"), "68000\n").unwrap();
    std::fs::write(hwmon1.join("power1_average"), "18000000\n").unwrap();
    let (_, stale3) = read_cached_drm_sysfs(&cached);
    assert!(stale3, "vanished hwmon path must mark cache stale");
    let rediscovered = discover_drm_sysfs_in(&root).expect("rediscover card0");
    let (s4, stale4) = read_cached_drm_sysfs(&rediscovered);
    assert!(!stale4);
    assert_eq!(s4.gpu_temp_c, Some(68.0));
    assert_eq!(s4.gpu_power_w, Some(18.0));

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn collect_nvml_process_vram_retries_on_insufficient_size() {
    use nvml::{NVML_ERROR_INSUFFICIENT_SIZE, collect_nvml_process_vram};

    let empty = collect_nvml_process_vram(&[], |_, _| {
        panic!("query must not be called for empty targets");
    });
    assert!(empty.is_empty());

    let targets: Vec<u32> = (1..=80).collect();
    let mut calls = 0usize;
    let map = collect_nvml_process_vram(&targets, |count, ptr| {
        calls += 1;
        if calls == 1 {
            assert_eq!(*count, 64);
            *count = 80;
            return NVML_ERROR_INSUFFICIENT_SIZE;
        }
        assert!(*count >= 80);
        // SAFETY: `collect_nvml_process_vram` allocates a buffer of at least `*count >= 80` elements.
        unsafe {
            let slice = std::slice::from_raw_parts_mut(ptr, 80);
            for (i, slot) in slice.iter_mut().enumerate() {
                slot.pid = (i as u32) + 1;
                slot.used_gpu_memory = ((i as u64) + 1) * 1024;
            }
            // Sentinel entries must be ignored.
            slice[0].pid = 0;
            slice[1].used_gpu_memory = u64::MAX;
        }
        *count = 80;
        0
    });
    assert_eq!(calls, 2);
    assert_eq!(map.len(), 78);
    assert!(!map.contains_key(&0));
    assert!(!map.contains_key(&2));
    assert_eq!(map.get(&3), Some(&3072));
    assert_eq!(map.get(&80), Some(&(80 * 1024)));
}

#[cfg(unix)]
#[test]
fn format_proton_cpu_topology_formats_expected_syntax() {
    assert_eq!(format_proton_cpu_topology(&[]), None);
    assert_eq!(format_proton_cpu_topology(&[0]), Some("1:0".into()));
    assert_eq!(
        format_proton_cpu_topology(&[0, 1, 4, 5]),
        Some("4:0,1,4,5".into())
    );
    let sixteen: Vec<usize> = (0..16).collect();
    assert_eq!(
        format_proton_cpu_topology(&sixteen),
        Some("16:0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15".into())
    );
}
