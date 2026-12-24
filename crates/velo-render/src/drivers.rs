//! Keeps the Vulkan loader from loading drivers of graphics cards that are
//! not in this computer.
//!
//! Distributions install the drivers of every vendor side by side, and the
//! loader opens all of them to ask what they can do. With NVIDIA's and AMD's
//! installed next to an Intel GPU that is half of the time it takes to start.

use std::ffi::OsString;

/// PCI vendors and the driver manifests that serve only their cards.
#[cfg(target_os = "linux")]
const DRIVERS: [(u32, &[&str]); 3] = [
    (0x8086, &["intel_icd*", "intel_hasvk_icd*"]),
    (0x1002, &["radeon_icd*", "amd_icd*", "amd_pro_icd*"]),
    (0x10de, &["nvidia_icd*", "nouveau_icd*"]),
];

/// What the loader should not load when the computer has cards of `present`;
/// `None` when nothing is certain and it had better look for itself.
#[cfg(target_os = "linux")]
fn absent(present: &[u32]) -> Option<String> {
    if !present.iter().any(|v| DRIVERS.iter().any(|(d, _)| d == v)) {
        return None;
    }
    let names = DRIVERS.iter().filter(|(v, _)| !present.contains(v)).flat_map(|(_, names)| names.iter().copied());
    Some(names.collect::<Vec<_>>().join(",")).filter(|n| !n.is_empty())
}

/// PCI vendors of the graphics cards the kernel has a driver for.
#[cfg(target_os = "linux")]
fn present() -> Vec<u32> {
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| std::fs::read_to_string(e.path().join("device/vendor")).ok())
        .filter_map(|v| u32::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok())
        .collect()
}

/// The variable to set before the first [`crate::Renderer`] is made, if there
/// is anything to leave out. The user's own choice of drivers is respected.
#[cfg(target_os = "linux")]
pub fn loader_setting() -> Option<(&'static str, OsString)> {
    const NAME: &str = "VK_LOADER_DRIVERS_DISABLE";
    const CHOICES: [&str; 4] = [NAME, "VK_LOADER_DRIVERS_SELECT", "VK_DRIVER_FILES", "VK_ICD_FILENAMES"];
    if CHOICES.iter().any(|v| std::env::var_os(v).is_some()) {
        return None;
    }
    // NVIDIA's driver may be in use without a DRM device.
    let mut cards = present();
    if std::path::Path::new("/proc/driver/nvidia/version").exists() {
        cards.push(0x10de);
    }
    absent(&cards).map(|names| (NAME, names.into()))
}

/// Windows installs only the drivers of the cards it finds.
#[cfg(not(target_os = "linux"))]
pub fn loader_setting() -> Option<(&'static str, OsString)> {
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_drivers_without_a_card_are_left_out() {
        let intel = absent(&[0x8086]).unwrap();
        assert!(intel.contains("nvidia") && intel.contains("radeon") && !intel.contains("intel"));
        let both = absent(&[0x8086, 0x10de]).unwrap();
        assert!(both.contains("radeon") && !both.contains("nvidia") && !both.contains("nouveau"));
        // A virtual machine or an unknown card: leave the choice to the loader.
        assert_eq!(absent(&[]), None);
        assert_eq!(absent(&[0x1af4]), None);
        assert_eq!(absent(&[0x8086, 0x1002, 0x10de]), None);
    }
}
