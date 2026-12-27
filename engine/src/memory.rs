//! How much memory this computer can still give, asked before a model is started or used.

/// Memory in the computer and what is still available, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    pub available: u64,
}

impl Memory {
    /// `None` where it cannot be told (callers then keep to the least memory).
    pub fn now() -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            // The level is the share of memory macOS counts as available, in percent.
            let out = std::process::Command::new("/usr/sbin/sysctl")
                .args(["-n", "hw.memsize", "kern.memorystatus_level"])
                .output()
                .ok()?;
            Self::from_sysctl(&String::from_utf8_lossy(&out.stdout))
        }
        #[cfg(target_os = "linux")]
        {
            Self::from_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
        }
        #[cfg(windows)]
        {
            crate::win::memory().map(|(total, available)| Self { total, available })
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            None
        }
    }

    /// Less than a tenth of the memory is left.
    pub fn is_low(&self) -> bool {
        self.available < self.total / 10
    }

    #[cfg(any(target_os = "macos", test))]
    fn from_sysctl(text: &str) -> Option<Self> {
        let mut lines = text.lines().map(|l| l.trim().parse::<u64>().ok());
        let total = lines.next()??;
        let percent = lines.next()??.min(100);
        Some(Self {
            total,
            available: total / 100 * percent,
        })
    }

    #[cfg(any(target_os = "linux", test))]
    fn from_meminfo(text: &str) -> Option<Self> {
        let kib = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key))?
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<u64>()
                .ok()
        };
        Some(Self {
            total: kib("MemTotal:")? * 1024,
            available: kib("MemAvailable:")? * 1024,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_system_says() {
        let m = Memory::from_sysctl("17179869184\n9\n").unwrap();
        assert_eq!(m.total, 17_179_869_184);
        assert!(m.is_low());
        assert!(!Memory::from_sysctl("17179869184\n55\n").unwrap().is_low());
        assert_eq!(Memory::from_sysctl("17179869184\n"), None);
        assert_eq!(
            Memory::from_meminfo("MemTotal:  1000 kB\nMemFree: 1 kB\nMemAvailable:  500 kB\n"),
            Some(Memory {
                total: 1_024_000,
                available: 512_000
            })
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn this_computer_says_how_much_is_left() {
        let m = Memory::now().unwrap();
        assert!(m.total > 0 && m.available <= m.total);
    }
}
