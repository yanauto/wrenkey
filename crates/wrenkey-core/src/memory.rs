#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
use std::process::Command;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::config::HardwareTier;
use crate::models::{GpuBackend, HardwareProfile, ProcessMemorySnapshot};

const GIB: u64 = 1024 * 1024 * 1024;

pub fn current_process_memory() -> ProcessMemorySnapshot {
    let pid = std::process::id();
    process_memory(pid).unwrap_or(ProcessMemorySnapshot {
        pid,
        phys_footprint_bytes: 0,
        resident_bytes: 0,
    })
}

pub fn process_memory(pid: u32) -> Option<ProcessMemorySnapshot> {
    if pid == 0 {
        return None;
    }

    #[cfg(target_os = "macos")]
    if let Some(snapshot) = macos_proc_pid_rusage(pid) {
        return Some(snapshot);
    }

    let mut sys = System::new();
    let target = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::new().with_memory(),
    );
    let proc_info = sys.process(target)?;
    let rss = proc_info.memory();
    Some(ProcessMemorySnapshot {
        pid,
        phys_footprint_bytes: rss,
        resident_bytes: rss,
    })
}

pub fn total_phys_footprint_bytes(pids: &[u32]) -> u64 {
    pids.iter()
        .filter_map(|&pid| process_memory(pid))
        .map(|snap| snap.phys_footprint_bytes)
        .sum()
}

pub fn detect_hardware_profile() -> HardwareProfile {
    let mut sys = System::new_all();
    sys.refresh_memory();
    sys.refresh_cpu_all();

    let total_ram_bytes = sys.total_memory();
    let available_ram_bytes = sys.available_memory();
    let cpu_cores = sys.cpus().len().max(1);
    let cpu_brand = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::env::consts::ARCH.to_string());

    let (gpu_backend, gpu_name) = detect_gpu_backend(&cpu_brand);
    let recommended_tier = recommend_hardware_tier(total_ram_bytes, gpu_backend);

    HardwareProfile {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu_brand,
        cpu_cores,
        total_ram_bytes,
        available_ram_bytes,
        gpu_backend,
        gpu_name,
        recommended_tier,
    }
}

pub fn recommend_hardware_tier(total_ram_bytes: u64, gpu_backend: GpuBackend) -> HardwareTier {
    let has_gpu = gpu_backend != GpuBackend::CpuOnly;
    if has_gpu && total_ram_bytes >= 15 * GIB {
        HardwareTier::Full
    } else if (has_gpu && total_ram_bytes >= 10 * GIB) || total_ram_bytes >= 16 * GIB {
        HardwareTier::Balanced
    } else {
        HardwareTier::Lite
    }
}

pub fn resolve_hardware_tier(requested: HardwareTier, profile: &HardwareProfile) -> HardwareTier {
    match requested {
        HardwareTier::Auto => profile.recommended_tier,
        explicit => explicit,
    }
}

fn detect_gpu_backend(cpu_brand: &str) -> (GpuBackend, Option<String>) {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return (GpuBackend::Metal, Some(format!("{cpu_brand} (Metal)")));
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = cpu_brand;
        if let Some(name) = probe_nvidia_gpu() {
            return (GpuBackend::Cuda, Some(name));
        }
        if has_vulkan_runtime() {
            return (GpuBackend::Vulkan, Some("Vulkan Compute GPU".to_string()));
        }
        (GpuBackend::CpuOnly, None)
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn probe_nvidia_gpu() -> Option<String> {
    let output = Command::new("nvidia-smi")
        .args(["--query-gpu=name", "--format=csv,noheader"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn has_vulkan_runtime() -> bool {
    #[cfg(target_os = "windows")]
    {
        if let Some(sys_root) = std::env::var_os("SystemRoot") {
            let dll = std::path::PathBuf::from(sys_root).join("System32\\vulkan-1.dll");
            return dll.is_file();
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = Command::new("vulkaninfo");
        std::path::Path::new("/usr/lib/libvulkan.so.1").exists()
            || std::path::Path::new("/usr/lib64/libvulkan.so.1").exists()
    }
}

#[cfg(target_os = "macos")]
fn macos_proc_pid_rusage(pid: u32) -> Option<ProcessMemorySnapshot> {
    // Querying RUSAGE_INFO_V4 returns `ri_phys_footprint`, matching macOS Activity Monitor.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let status = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V4,
            (&mut info as *mut libc::rusage_info_v4).cast::<libc::rusage_info_t>(),
        )
    };
    if status != 0 {
        return None;
    }
    Some(ProcessMemorySnapshot {
        pid,
        phys_footprint_bytes: info.ri_phys_footprint,
        resident_bytes: info.ri_resident_size,
    })
}
