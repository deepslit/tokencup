#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn private_memory_bytes(pid: sysinfo::Pid) -> Option<u64> {
    use std::{fs, path::PathBuf, sync::OnceLock};

    static PAGE_SIZE: OnceLock<Option<u64>> = OnceLock::new();
    let mut path = PathBuf::from(format!("/proc/{}/smaps_rollup", pid.as_u32()));
    fs::read_to_string(&path)
        .ok()
        .and_then(|rollup| parse_smaps_rollup(&rollup))
        .or_else(|| {
            path.set_file_name("statm");
            let statm = fs::read_to_string(path).ok()?;
            let page_size = *PAGE_SIZE.get_or_init(|| {
                // SAFETY: sysconf with this selector only queries the system page size.
                u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
                    .ok()
                    .filter(|size| *size > 0)
            });
            parse_statm(&statm, page_size?)
        })
}

fn parse_smaps_rollup(rollup: &str) -> Option<u64> {
    let mut clean = None;
    let mut dirty = None;
    for (label, value) in rollup.lines().filter_map(|line| line.split_once(':')) {
        let field = match label {
            "Private_Clean" => &mut clean,
            "Private_Dirty" => &mut dirty,
            _ => continue,
        };
        let mut parts = value.split_ascii_whitespace();
        let kib = parts.next()?.parse::<u64>().ok()?;
        if parts.next() != Some("kB") {
            return None;
        }
        *field = Some(kib);
    }
    clean?.checked_add(dirty?)?.checked_mul(1024)
}

fn parse_statm(statm: &str, page_size: u64) -> Option<u64> {
    let mut fields = statm.split_ascii_whitespace().skip(1);
    let resident = fields.next()?.parse::<u64>().ok()?;
    let shared = fields.next()?.parse::<u64>().ok()?;
    resident.saturating_sub(shared).checked_mul(page_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smaps_rollup_sums_only_private_clean_and_dirty_kib() {
        let rollup = "55-7f ---p 00000000 00:00 0 [rollup]\n\
                      Rss:             1000 kB\n\
                      Shared_Clean:     120 kB\n\
                      Shared_Dirty:      40 kB\n\
                      Private_Clean:     64 kB\n\
                      Private_Dirty:    128 kB\n\
                      Private_Hugetlb:   32 kB\n";
        assert_eq!(parse_smaps_rollup(rollup), Some(192 * 1024));
        assert_eq!(
            parse_smaps_rollup("Private_Clean: 0 kB\nPrivate_Dirty: 0 kB\n"),
            Some(0)
        );
    }

    #[test]
    fn smaps_rollup_rejects_missing_invalid_and_overflowing_fields() {
        for rollup in [
            "Private_Dirty: 4 kB",
            "Private_Dirty: 4 kB\nPrivate_Clean: malformed kB",
            "Private_Dirty: 4 MB\nPrivate_Clean: 4 kB",
            "Private_Dirty: 4 kB\nPrivate_Clean: 18446744073709551615 kB",
        ] {
            assert_eq!(parse_smaps_rollup(rollup), None);
        }
    }

    #[test]
    fn statm_converts_resident_minus_shared_pages_to_bytes() {
        assert_eq!(parse_statm("100 70 20 1 0 10 0\n", 8192), Some(50 * 8192));
        assert_eq!(parse_statm("100 10 20 1 0 10 0\n", 4096), Some(0));
        assert_eq!(parse_statm("100 70", 4096), None);
        assert_eq!(parse_statm("100 70 ? 1 0 10 0", 4096), None);
        assert_eq!(parse_statm("100 18446744073709551615 0", 4096), None);
    }
}
