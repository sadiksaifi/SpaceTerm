//! The processes in SpaceTerm Core's systemd control group, read from cgroup v2 and procfs.
//!
//! A Terminal Session's process that leaves its session, through `setsid` or a daemon's double
//! fork, stays in the Core's control group. The service manager keeps it there after the Core's
//! own process exits. These reads tell such leftovers apart from the Core and its live Terminal
//! Sessions without reading any process's arguments, environment or name.
use crate::CoreError;

/// Where the unified cgroup hierarchy is mounted.
const ROOT: &str = "/sys/fs/cgroup";
/// More processes than any Core and its Terminal Sessions hold. A larger group is unverifiable.
const MAX_TASKS: usize = 65_536;

/// One process in a control group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Task {
    pub(crate) pid: i32,
    /// The process's parent.
    pub(crate) parent: i32,
    /// The process's session ID.
    pub(crate) session: i32,
    /// When the process started, in clock ticks after boot. With `pid` it names one process.
    pub(crate) start: u64,
}

/// Whether every process in `members` is in the Core's session `core` or in one of the live
/// Terminal Sessions `sessions`. Each Terminal Session's shell leads its own session, so a
/// process that left a Terminal Session's session, or outlived it, is outside both.
pub(crate) fn confined_to(members: &[Task], core: i32, sessions: &[i32]) -> bool {
    members
        .iter()
        .all(|task| task.session == core || sessions.contains(&task.session))
}

/// The sessions of the live Terminal Sessions in `members`: each shell leads its own session
/// and is a child of the Core's process `core`.
pub(crate) fn live_sessions(members: &[Task], core: i32) -> Vec<i32> {
    members
        .iter()
        .filter(|task| task.pid == task.session && task.parent == core)
        .map(|task| task.session)
        .collect()
}

/// Refuses with [`CoreError::CleanupUnresolved`] unless this process's control group holds only
/// the Core and the live Terminal Sessions whose session IDs are `sessions`. A group that cannot
/// be read whole, or a read that doesn't find this process in it, refuses the same way.
pub(crate) fn confine(sessions: &[i32]) -> Result<(), CoreError> {
    let refused = |_| CoreError::CleanupUnresolved;
    let group = own_group().map_err(refused)?;
    let members = members(&group, true).map_err(refused)?;
    // SAFETY: getsid and getpid have no preconditions.
    let (core, own) = unsafe { (libc::getsid(0), libc::getpid()) };
    if core < 1
        || !members.iter().any(|task| task.pid == own)
        || !confined_to(&members, core, sessions)
    {
        return Err(CoreError::CleanupUnresolved);
    }
    Ok(())
}

/// This process's control group in the unified hierarchy.
pub(crate) fn own_group() -> Result<String, CoreError> {
    let text =
        std::fs::read_to_string("/proc/self/cgroup").map_err(|_| CoreError::ServiceUnavailable)?;
    parse_group(&text).ok_or(CoreError::ServiceUnavailable)
}

/// The unified hierarchy's entry of a `/proc/PID/cgroup` file.
fn parse_group(text: &str) -> Option<String> {
    let mut found = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("0::") {
            if found.is_some() {
                return None;
            }
            found = Some(valid_group(path)?.to_owned());
        }
    }
    found
}

/// A control group path that stays beneath the hierarchy's root.
pub(crate) fn valid_group(path: &str) -> Option<&str> {
    (path.starts_with('/')
        && path.len() > 1
        && path
            .split('/')
            .skip(1)
            .all(|part| !part.is_empty() && part != "." && part != ".."))
    .then_some(path)
}

/// Every process in `group` and its descendant groups. A process that exits while it is read
/// is left out, but one the group still lists that can't be read, such as another account's
/// process that `hidepid` hides, makes the read fail. An absent group has no processes unless
/// `present` requires it.
pub(crate) fn members(group: &str, present: bool) -> Result<Vec<Task>, CoreError> {
    let group = valid_group(group).ok_or(CoreError::ServiceUnavailable)?;
    let root = std::path::PathBuf::from(format!("{ROOT}{group}"));
    let mut pending = vec![root.clone()];
    let mut tasks = Vec::new();
    while let Some(directory) = pending.pop() {
        let listing = directory.join("cgroup.procs");
        let procs = match std::fs::read_to_string(&listing) {
            Ok(procs) => procs,
            // A group the service manager removed meanwhile holds nothing.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && !(present && directory == root) =>
            {
                continue;
            }
            Err(_) => return Err(CoreError::ServiceUnavailable),
        };
        for line in procs.lines() {
            let pid = line
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|pid| *pid > 0)
                .ok_or(CoreError::ServiceUnavailable)?;
            match task(pid)? {
                Some(task) => tasks.push(task),
                None if listed(&listing, pid) && !zombie(pid) => {
                    return Err(CoreError::ServiceUnavailable);
                }
                None => {}
            }
            if tasks.len() > MAX_TASKS {
                return Err(CoreError::ServiceUnavailable);
            }
        }
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(CoreError::ServiceUnavailable),
        };
        for entry in entries {
            let entry = entry.map_err(|_| CoreError::ServiceUnavailable)?;
            if entry
                .file_type()
                .map_err(|_| CoreError::ServiceUnavailable)?
                .is_dir()
            {
                pending.push(entry.path());
            }
        }
    }
    Ok(tasks)
}

/// Whether the group listing at `path` lists `pid` now.
fn listed(path: &std::path::Path, pid: i32) -> bool {
    std::fs::read_to_string(path).map_or(true, |procs| {
        procs
            .lines()
            .any(|line| line.trim().parse::<i32>() == Ok(pid))
    })
}

/// Whether `pid` is readable and has exited without being reaped.
fn zombie(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|text| {
        text.rfind(')')
            .and_then(|end| text.get(end + 1..))
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|state| matches!(state, "Z" | "X" | "x"))
    })
}

/// The live process `pid`, or `None` once it exited. A zombie has exited.
pub(crate) fn task(pid: i32) -> Result<Option<Task>, CoreError> {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) => Ok(parse_stat(&text).map(|(parent, session, start)| Task {
            pid,
            parent,
            session,
            start,
        })),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH) =>
        {
            Ok(None)
        }
        Err(_) => Err(CoreError::ServiceUnavailable),
    }
}

/// The parent, session and start time of a `/proc/PID/stat` line, or `None` for a zombie. The
/// command name may hold spaces and parentheses, so the fields after it start at its last `)`.
fn parse_stat(text: &str) -> Option<(i32, i32, u64)> {
    let fields: Vec<&str> = text
        .get(text.rfind(')')? + 1..)?
        .split_whitespace()
        .collect();
    // Fields counted from 1: 3 state, 4 parent, 6 session, 22 start time.
    if matches!(*fields.first()?, "Z" | "X" | "x") {
        return None;
    }
    Some((
        fields.get(1)?.parse().ok()?,
        fields.get(3)?.parse().ok()?,
        fields.get(19)?.parse().ok()?,
    ))
}

/// The control group of the live process `pid`, or `None` once it exited.
fn group_of(pid: i32) -> Option<String> {
    parse_group(&std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?)
}

/// Whether the process `task` names is still alive in `group`.
pub(crate) fn present(task: &Task, group: &str) -> bool {
    matches!(self::task(task.pid), Ok(Some(found)) if found.start == task.start)
        && group_of(task.pid).is_some_and(|found| in_group(&found, group))
}

fn in_group(found: &str, group: &str) -> bool {
    found == group
        || found
            .strip_prefix(group)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Sends `signal` to the exact process `task` names, only while it is still in `group`. The
/// process descriptor is opened before the check, so a reused process ID never receives it.
/// Returns whether it was sent.
pub(crate) fn signal(task: &Task, group: &str, signal: libc::c_int) -> bool {
    // SAFETY: pidfd_open takes a process ID and flags, and returns a new descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, task.pid, 0) };
    let Ok(fd) = libc::c_int::try_from(fd) else {
        return false;
    };
    if fd < 0 {
        return false;
    }
    // SAFETY: pidfd_open returned this descriptor, which nothing else owns.
    let fd = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    if !present(task, group) {
        return false;
    }
    // SAFETY: the descriptor is live; a null info pointer sends the signal as kill(2) does.
    unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            std::os::fd::AsRawFd::as_raw_fd(&fd),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        ) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unified_entry_names_the_group_and_refuses_paths_that_leave_the_root() {
        assert_eq!(
            parse_group(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/core.service\n"
            )
            .as_deref(),
            Some("/user.slice/user-1000.slice/user@1000.service/app.slice/core.service")
        );
        assert_eq!(
            parse_group("1:name=systemd:/x\n0::/a/b\n").as_deref(),
            Some("/a/b")
        );
        for refused in [
            "0::/\n",
            "0::relative\n",
            "0::/a/../b\n",
            "0::/a//b\n",
            "0::/a\n0::/b\n",
            "",
        ] {
            assert_eq!(parse_group(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn stat_fields_follow_the_last_parenthesis_of_the_command_name() {
        let line = "4242 (a) b (c)) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10 0\n";
        assert_eq!(parse_stat(line), Some((1, 4242, 987654)));
        assert_eq!(
            parse_stat("7 (zsh) Z 1 7 7 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0 0\n"),
            None
        );
        assert_eq!(parse_stat("7 (truncated) S 1 7"), None);
    }

    #[test]
    fn only_the_core_and_live_terminal_sessions_may_share_the_group() {
        let task = |pid, session| Task {
            pid,
            parent: if pid == session && pid != 100 { 100 } else { 1 },
            session,
            start: 1,
        };
        // The Core, a Git child in its session, and two live shells with a job each.
        let members = [
            task(100, 100),
            task(101, 100),
            task(200, 200),
            task(201, 200),
            task(300, 300),
        ];
        assert!(confined_to(&members, 100, &[200, 300]));
        // No live Terminal Session: only the Core's own session may remain.
        assert!(!confined_to(&members, 100, &[]));
        // A process that left a live shell's session through setsid.
        let escaped = [task(100, 100), task(200, 200), task(250, 250)];
        assert!(!confined_to(&escaped, 100, &[200]));
        // The Core's live shells lead their sessions and are its children; an escaped session
        // leader is not.
        let mut detached = escaped;
        detached[2].parent = 1;
        assert_eq!(live_sessions(&detached, 100), [200]);
    }

    #[test]
    fn group_membership_includes_descendant_groups_only() {
        assert!(in_group("/a/core.service", "/a/core.service"));
        assert!(in_group("/a/core.service/child", "/a/core.service"));
        assert!(!in_group("/a/core.service-other", "/a/core.service"));
    }

    #[test]
    fn this_process_reads_its_own_group_and_finds_itself_there() {
        let Ok(group) = own_group() else {
            // A host without the unified hierarchy cannot verify membership at all.
            assert!(confine(&[]).is_err());
            return;
        };
        let own = task(i32::try_from(std::process::id()).unwrap())
            .unwrap()
            .unwrap();
        assert!(present(&own, &group));
        assert!(members(&group, true).unwrap().contains(&own));
        // A group that doesn't exist holds nothing, unless the caller requires it.
        let absent = format!("{group}/spaceterm-absent");
        assert_eq!(members(&absent, false), Ok(Vec::new()));
        assert!(members(&absent, true).is_err());
    }
}
