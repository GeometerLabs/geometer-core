//! What a process id stands for right now, before Geometer signals it: a pid kept in a file (a Guard's `guard.pid`, a
//! check worker's record) may have been reused by another program after an exit or a reboot.

/// The state letters (`ps` STAT; `Z` is an exited process not yet reaped) and the full command line of `pid`, or
/// `None` when no such process exists. Reads `/proc` where there is one (Linux, including Alpine, whose minimal `ps`
/// has no `-p`), else asks `ps` (macOS).
pub fn stat_and_args(pid: i32) -> Option<(String, String)> {
    if pid <= 0 {
        return None;
    }
    let proc_dir = std::path::Path::new("/proc").join(pid.to_string());
    if std::path::Path::new("/proc/self/stat").exists() {
        let stat = std::fs::read_to_string(proc_dir.join("stat")).ok()?;
        // "<pid> (<name>) <state> ...": the name may contain spaces and parentheses, so read after the last ')'.
        let state = stat.rsplit_once(')')?.1.split_whitespace().next()?.to_string();
        let cmdline = std::fs::read(proc_dir.join("cmdline")).unwrap_or_default();
        let args =
            String::from_utf8_lossy(&cmdline).split('\0').filter(|a| !a.is_empty()).collect::<Vec<_>>().join(" ");
        return Some((state, args));
    }
    let o =
        std::process::Command::new("ps").args(["-ww", "-o", "stat=,args=", "-p", &pid.to_string()]).output().ok()?;
    if !o.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&o.stdout);
    let line = text.lines().next()?.trim();
    let (stat, args) = line.split_once(char::is_whitespace)?;
    Some((stat.to_string(), args.trim().to_string()))
}

fn is_dead_state(stat: &str) -> bool {
    stat.starts_with('Z') || stat.starts_with('X') || stat.starts_with('x')
}

/// Whether `pid` is alive (not a zombie or dead task) and its command line contains `needle`.
pub fn alive_with(pid: i32, needle: &str) -> bool {
    stat_and_args(pid).is_some_and(|(stat, args)| !is_dead_state(&stat) && args.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_process_is_seen_with_its_arguments_and_a_gone_one_is_not() {
        let mut c = std::process::Command::new("sleep").arg("37").spawn().unwrap();
        let pid = c.id() as i32;
        // Wait briefly for /proc/<pid>/cmdline (Linux containers under parallel test load) to settle.
        let mut seen = None;
        for _ in 0..100 {
            if let Some((stat, args)) = stat_and_args(pid)
                && !is_dead_state(&stat)
                && args.contains("sleep 37")
            {
                seen = Some((stat, args));
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (stat, args) = seen.unwrap_or_else(|| {
            panic!("the child (pid {pid}) was not listed with args 'sleep 37': {:?}", stat_and_args(pid))
        });
        assert!(!is_dead_state(&stat) && args.contains("sleep 37"), "{stat} {args}");
        assert!(alive_with(pid, "sleep 37") && !alive_with(pid, "geo-guard"));
        c.kill().unwrap();
        // Killed but not reaped yet: a zombie, which is not alive. Allow up to 5s on a busy container.
        for _ in 0..250 {
            if !alive_with(pid, "sleep") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!alive_with(pid, "sleep"), "killed child still seen alive: {:?}", stat_and_args(pid));
        c.wait().unwrap();
        assert!(stat_and_args(pid).is_none() || !alive_with(pid, "sleep 37"));
    }
}
