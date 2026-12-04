//! The processes in SpaceTerm Core's systemd control group, read from the cgroup hierarchy
//! systemd tracks services in and from procfs.
//!
//! A Terminal Session's process that leaves its session, through `setsid` or a daemon's double
//! fork, stays in the Core's control group. The service manager keeps it there after the Core's
//! own process exits. These reads tell such leftovers apart from the Core and its live Terminal
//! Sessions without reading any process's arguments, environment or name.
use crate::CoreError;

/// The cgroup hierarchy systemd tracks services in: the unified one, mounted alone or beside
/// legacy controllers, or else a legacy `name=systemd` one. The service manager names a unit's
/// group by the same path in either.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Hierarchy {
    root: std::path::PathBuf,
    unified: bool,
}

impl Hierarchy {
    /// This computer's, read once from this process's mount table.
    pub(crate) fn current() -> Result<&'static Self, CoreError> {
        static FOUND: std::sync::OnceLock<Option<Hierarchy>> = std::sync::OnceLock::new();
        FOUND
            .get_or_init(|| {
                std::fs::read_to_string("/proc/self/mountinfo")
                    .ok()
                    .and_then(|text| parse_mounts(&text))
            })
            .as_ref()
            .ok_or(CoreError::ServiceUnavailable)
    }

    /// Where `group` is, once it is a valid group path.
    fn path(&self, group: &str) -> Option<std::path::PathBuf> {
        Some(self.root.join(valid_group(group)?.trim_start_matches('/')))
    }

    /// Whether any process remains in `group` or its descendant groups. Only cgroup v2 reports
    /// it in one read that can't miss a process that forked meanwhile. Under a legacy hierarchy
    /// every group's listing is read instead. An absent group holds none, as the service
    /// manager removes a unit's group only once it is empty.
    pub(crate) fn populated(&self, group: &str) -> Result<bool, CoreError> {
        let root = self.path(group).ok_or(CoreError::ServiceUnavailable)?;
        if self.unified {
            return match std::fs::read_to_string(root.join("cgroup.events")) {
                Ok(events) => match events
                    .lines()
                    .find_map(|line| line.strip_prefix("populated "))
                {
                    Some("0") => Ok(false),
                    Some("1") => Ok(true),
                    _ => Err(CoreError::ServiceUnavailable),
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(_) => Err(CoreError::CleanupUnresolved),
            };
        }
        let mut pending = vec![root];
        while let Some(directory) = pending.pop() {
            match std::fs::read_to_string(directory.join("cgroup.procs")) {
                Ok(procs) if !procs.trim().is_empty() => return Ok(true),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err(CoreError::CleanupUnresolved),
            }
            pending.extend(subgroups(&directory).map_err(|_| CoreError::CleanupUnresolved)?);
        }
        Ok(false)
    }
}

/// The hierarchy a `/proc/self/mountinfo` table mounts, its root mounted whole. A unified one
/// wins over a legacy `name=systemd` one, as systemd itself prefers it.
fn parse_mounts(text: &str) -> Option<Hierarchy> {
    let mut legacy = None;
    for line in text.lines() {
        let Some((mount, source)) = line.split_once(" - ") else {
            continue;
        };
        // Fields counted from 1: 4 root, 5 mount point. After the separator: type, source and
        // super options. A mount point with an escaped character is never chosen.
        let mount: Vec<&str> = mount.split(' ').collect();
        let source: Vec<&str> = source.split(' ').collect();
        let (Some(&"/"), Some(point)) = (mount.get(3), mount.get(4)) else {
            continue;
        };
        if !point.starts_with('/') || point.contains('\\') {
            continue;
        }
        let root = std::path::PathBuf::from(point);
        match source.first() {
            Some(&"cgroup2") => {
                return Some(Hierarchy {
                    root,
                    unified: true,
                });
            }
            Some(&"cgroup")
                if legacy.is_none()
                    && source
                        .get(2)
                        .is_some_and(|options| options.split(',').any(|o| o == "name=systemd")) =>
            {
                legacy = Some(Hierarchy {
                    root,
                    unified: false,
                });
            }
            _ => {}
        }
    }
    legacy
}

/// The groups directly beneath `directory`. An absent one has none.
fn subgroups(directory: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found.push(entry.path());
        }
    }
    Ok(found)
}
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

/// This process's control group in the hierarchy systemd tracks services in.
pub(crate) fn own_group() -> Result<String, CoreError> {
    let unified = Hierarchy::current()?.unified;
    let text =
        std::fs::read_to_string("/proc/self/cgroup").map_err(|_| CoreError::ServiceUnavailable)?;
    parse_group(&text, unified).ok_or(CoreError::ServiceUnavailable)
}

/// The entry of a `/proc/PID/cgroup` file in the unified hierarchy, or in the legacy
/// `name=systemd` one.
fn parse_group(text: &str, unified: bool) -> Option<String> {
    let mut found = None;
    for line in text.lines() {
        let mut fields = line.splitn(3, ':');
        let (Some(_), Some(controllers), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let matches = if unified {
            line.starts_with("0::")
        } else {
            controllers.split(',').any(|name| name == "name=systemd")
        };
        if matches {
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
    let root = Hierarchy::current()?
        .path(group)
        .ok_or(CoreError::ServiceUnavailable)?;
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
        pending.extend(subgroups(&directory).map_err(|_| CoreError::ServiceUnavailable)?);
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

/// The live process `pid`, or `None` once it exited. A zombie has exited, unless its main
/// thread alone did: procfs then reports the process as a zombie while its other threads run.
pub(crate) fn task(pid: i32) -> Result<Option<Task>, CoreError> {
    let gone = |error: &std::io::Error| {
        error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
    };
    let text = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) => text,
        Err(error) if gone(&error) => return Ok(None),
        Err(_) => return Err(CoreError::ServiceUnavailable),
    };
    let Some((state, parent, session, start)) = parse_stat(&text) else {
        return Ok(None);
    };
    let live = match state {
        "X" | "x" => false,
        // A zombie lists only itself among its threads once every thread exited.
        "Z" => match std::fs::read_dir(format!("/proc/{pid}/task")) {
            Ok(threads) => threads.take(2).count() > 1,
            Err(error) if gone(&error) => false,
            Err(_) => return Err(CoreError::ServiceUnavailable),
        },
        _ => true,
    };
    Ok(live.then_some(Task {
        pid,
        parent,
        session,
        start,
    }))
}

/// The state, parent, session and start time of a `/proc/PID/stat` line. The command name may
/// hold spaces and parentheses, so the fields after it start at its last `)`.
fn parse_stat(text: &str) -> Option<(&str, i32, i32, u64)> {
    let fields: Vec<&str> = text
        .get(text.rfind(')')? + 1..)?
        .split_whitespace()
        .collect();
    // Fields counted from 1: 3 state, 4 parent, 6 session, 22 start time.
    Some((
        fields.first()?,
        fields.get(1)?.parse().ok()?,
        fields.get(3)?.parse().ok()?,
        fields.get(19)?.parse().ok()?,
    ))
}

/// The control group of the live process `pid`, or `None` once it exited.
fn group_of(pid: i32) -> Option<String> {
    parse_group(
        &std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?,
        Hierarchy::current().ok()?.unified,
    )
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
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/core.service\n",
                true
            )
            .as_deref(),
            Some("/user.slice/user-1000.slice/user@1000.service/app.slice/core.service")
        );
        assert_eq!(
            parse_group("1:name=systemd:/x\n0::/a/b\n", true).as_deref(),
            Some("/a/b")
        );
        // A legacy hierarchy names the group in systemd's own named hierarchy.
        assert_eq!(
            parse_group("2:cpu,cpuacct:/c\n1:name=systemd:/x/y\n0::/\n", false).as_deref(),
            Some("/x/y")
        );
        for refused in [
            "0::/\n",
            "0::relative\n",
            "0::/a/../b\n",
            "0::/a//b\n",
            "0::/a\n0::/b\n",
            "",
        ] {
            assert_eq!(parse_group(refused, true), None, "{refused:?}");
        }
    }

    #[test]
    fn stat_fields_follow_the_last_parenthesis_of_the_command_name() {
        let line = "4242 (a) b (c)) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10 0\n";
        assert_eq!(parse_stat(line), Some(("S", 1, 4242, 987654)));
        assert_eq!(
            parse_stat("7 (zsh) Z 1 7 7 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0 0\n"),
            Some(("Z", 1, 7, 5))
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

    /// systemd mounts the unified hierarchy alone, beside legacy controllers, or not at all.
    #[test]
    fn the_hierarchy_is_the_unified_one_wherever_it_is_mounted_or_else_systemds_named_one() {
        let unified =
            "29 23 0:26 / /sys/fs/cgroup rw,nosuid shared:4 - cgroup2 cgroup2 rw,nsdelegate\n";
        assert_eq!(
            parse_mounts(unified),
            Some(Hierarchy {
                root: "/sys/fs/cgroup".into(),
                unified: true
            })
        );
        let hybrid = "\
30 23 0:27 / /sys/fs/cgroup ro,nosuid shared:5 - tmpfs tmpfs ro,mode=755
31 30 0:28 / /sys/fs/cgroup/unified rw,nosuid shared:6 - cgroup2 cgroup2 rw,nsdelegate
32 30 0:29 / /sys/fs/cgroup/systemd rw,nosuid shared:7 - cgroup cgroup rw,xattr,name=systemd
";
        assert_eq!(
            parse_mounts(hybrid),
            Some(Hierarchy {
                root: "/sys/fs/cgroup/unified".into(),
                unified: true
            })
        );
        let legacy = "\
30 23 0:27 / /sys/fs/cgroup ro,nosuid shared:5 - tmpfs tmpfs ro,mode=755
32 30 0:29 / /sys/fs/cgroup/systemd rw,nosuid shared:7 - cgroup cgroup rw,xattr,name=systemd
33 30 0:30 / /sys/fs/cgroup/cpu rw,nosuid shared:8 - cgroup cgroup rw,cpu,cpuacct
";
        assert_eq!(
            parse_mounts(legacy),
            Some(Hierarchy {
                root: "/sys/fs/cgroup/systemd".into(),
                unified: false
            })
        );
        // A part of a hierarchy mounted elsewhere, as in a container, isn't its root.
        let partial = "40 23 0:26 /user.slice /mnt rw - cgroup2 cgroup2 rw\n";
        assert_eq!(parse_mounts(partial), None);
        assert_eq!(parse_mounts(""), None);
    }

    /// A process whose main thread called `pthread_exit` reads as a zombie in procfs while its
    /// other threads run. It is live, so it counts in every check and can be ended.
    #[test]
    fn a_process_whose_main_thread_alone_exited_is_live() {
        extern "C" fn worker(_: *mut libc::c_void) -> *mut libc::c_void {
            // SAFETY: sleep and _exit have no preconditions.
            unsafe {
                libc::sleep(30);
                libc::_exit(0)
            }
        }
        // SAFETY: the child only starts a thread and ends its main thread, then never returns
        // into the test harness.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // SAFETY: a fresh thread runs `worker`. The main thread then ends alone through the
            // thread-exit system call, as `pthread_exit` does, without unwinding the harness.
            unsafe {
                let mut thread: libc::pthread_t = 0;
                if libc::pthread_create(&mut thread, std::ptr::null(), worker, std::ptr::null_mut())
                    != 0
                {
                    libc::_exit(1);
                }
                libc::syscall(libc::SYS_exit, 0);
                libc::_exit(1);
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|text| parse_stat(&text).is_some_and(|(state, ..)| state == "Z"))
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the main thread never exited"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let found = task(pid).unwrap();
        // SAFETY: the child is this process's own; SIGKILL ends it and waitpid reaps it.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
        let found = found.expect("a process with a running thread is live");
        assert_eq!(found.pid, pid);
        assert_eq!(task(pid), Ok(None));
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
