/// Monitor de sistema para o sono autonomo (P6): CPU e RAM livre,
/// portavel Windows e Linux.
///
/// CPU: dois amostras cumulativas desde o arranque; o uso e a diferenca
/// de ocupacao entre elas. RAM: leitura pontual.

/// (ticks de inatividade, ticks totais) desde o arranque do sistema.
pub fn cpu_sample() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetSystemTimes(
                lp_idle_time: *mut u64,
                lp_kernel_time: *mut u64,
                lp_user_time: *mut u64,
            ) -> i32;
        }
        let (mut idle, mut kernel, mut user) = (0u64, 0u64, 0u64);
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        // o kernel time ja inclui o idle
        Some((idle, kernel + user))
    }
    #[cfg(not(windows))]
    {
        let text = std::fs::read_to_string("/proc/stat").ok()?;
        let first = text.lines().next()?;
        let mut vals = first
            .split_whitespace()
            .skip(1)
            .filter_map(|x| x.parse::<u64>().ok());
        let user = vals.next().unwrap_or(0);
        let nice = vals.next().unwrap_or(0);
        let system = vals.next().unwrap_or(0);
        let idle = vals.next().unwrap_or(0);
        let iowait = vals.next().unwrap_or(0);
        let irq = vals.next().unwrap_or(0);
        let softirq = vals.next().unwrap_or(0);
        let steal = vals.next().unwrap_or(0);
        let total = user + nice + system + idle + iowait + irq + softirq + steal;
        Some((idle + iowait, total))
    }
}

/// percentagem de RAM livre (0..100).
pub fn ram_free_percent() -> f64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            dw_length: u32,
            dw_memory_load: u8,
            ull_total_phys: u64,
            ull_avail_phys: u64,
            ull_total_page_file: u64,
            ull_avail_page_file: u64,
            ull_total_virtual: u64,
            ull_avail_virtual: u64,
            ull_avail_extended_virtual: u64,
        }
        extern "system" {
            fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        }
        let mut s: MemoryStatusEx = unsafe { std::mem::zeroed() };
        s.dw_length = std::mem::size_of::<MemoryStatusEx>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 {
            50.0
        } else {
            100.0 - s.dw_memory_load as f64
        }
    }
    #[cfg(not(windows))]
    {
        let text = match std::fs::read_to_string("/proc/meminfo") {
            Ok(t) => t,
            Err(_) => return 50.0,
        };
        let mut total = 0u64;
        let mut avail = 0u64;
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("MemTotal:") {
                total = parse_kb(v);
            } else if let Some(v) = line.strip_prefix("MemAvailable:") {
                avail = parse_kb(v);
            }
        }
        if total == 0 {
            50.0
        } else {
            (total - avail.min(total)) as f64 / total as f64 * 100.0
        }
    }
}

#[cfg(not(windows))]
fn parse_kb(s: &str) -> u64 {
    s.trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}
