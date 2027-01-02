mod common;
use std::io::Write;
#[cfg(unix)]
use std::io::{BufRead, BufReader};
#[cfg(target_os = "linux")]
use std::net::{TcpListener, TcpStream, UdpSocket};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;
#[cfg(unix)]
use switchboard::process;
use switchboard::sys;
#[cfg(target_os = "linux")]
use switchboard::sys::{Socket, Transport};

fn me() -> i32 {
    std::process::id() as i32
}

// A child that stays alive for 30 seconds and its expected command line.
#[cfg(unix)]
const SLEEPER: [&str; 2] = ["sleep", "30"];
#[cfg(windows)]
const SLEEPER: [&str; 4] = ["ping", "-n", "30", "127.0.0.1"];
// A child that exits at once.
#[cfg(unix)]
const QUICK: [&str; 1] = ["true"];
#[cfg(windows)]
const QUICK: [&str; 3] = ["cmd", "/C", "exit"];

fn sleeper() -> std::process::Child {
    Command::new(SLEEPER[0])
        .args(&SLEEPER[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

fn quick() -> std::process::Child {
    Command::new(QUICK[0])
        .args(&QUICK[1..])
        .stdin(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn should_report_the_parent_and_a_stable_start_when_reading_own_stat() {
    let first = sys::stat(me()).unwrap().unwrap();
    let second = sys::stat(me()).unwrap().unwrap();
    assert_eq!(first.pid, me());
    assert_ne!(first.ppid, 0);
    assert_eq!(first.ppid, sys::parent_pid());
    #[cfg(unix)]
    assert_eq!(
        first.ppid,
        rustix::process::getppid().unwrap().as_raw_nonzero().get()
    );
    assert_ne!(first.starttime, 0);
    assert_eq!(first.starttime, second.starttime);
    assert!(!first.comm.is_empty());
}

#[cfg(unix)]
const PTY_CHILD: &str = "import os, pty, fcntl, termios, time
_, slave = pty.openpty()
parent = os.getpid()
if os.fork() == 0:
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    print(os.getpid(), os.ttyname(slave), flush=True)
    while os.getppid() == parent:
        time.sleep(0.2)
    os._exit(0)
time.sleep(120)
";

#[cfg(unix)]
#[test]
fn should_match_the_slave_device_when_the_child_has_a_controlling_pty() {
    let mut holder = Command::new("/usr/bin/python3")
        .args(["-c", PTY_CHILD])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(holder.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let (pid, slave) = line.trim().split_once(' ').unwrap();
    let stat = sys::stat(pid.parse().unwrap()).unwrap().unwrap();
    let expected = std::fs::metadata(slave).unwrap().rdev() as i32;
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert_ne!(stat.tty, 0);
    assert_eq!(stat.tty, expected);
    assert_eq!(
        sys::tty_path(stat.tty).as_deref(),
        Some(std::path::Path::new(slave))
    );
}

#[cfg(unix)]
#[test]
fn should_report_no_tty_when_the_child_started_a_new_session() {
    let mut command = Command::new("sleep");
    command.arg("30").stdin(Stdio::null());
    // SAFETY: the hook only calls setsid, which is async-signal-safe, so it may run between fork and exec.
    unsafe {
        command.pre_exec(|| rustix::process::setsid().map(|_| ()).map_err(Into::into));
    }
    let mut child = command.spawn().unwrap();
    let stat = sys::stat(child.id() as i32).unwrap().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(stat.tty, 0);
}

#[cfg(unix)]
#[test]
fn should_report_a_dead_lifetime_when_the_child_is_an_unreaped_zombie() {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = child.id() as i32;
    let first = sys::stat(pid).unwrap().unwrap();
    let key = process::ProcessKey {
        pid,
        starttime: first.starttime,
        boot: sys::boot_id(),
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while sys::stat(pid)
        .unwrap()
        .is_some_and(|stat| stat.state != sys::ProcState::Zombie)
    {
        assert!(std::time::Instant::now() < deadline, "child never exited");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(process::definitely_dead(key));
    child.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn should_read_the_init_process_when_it_is_not_ours() {
    assert!(sys::stat(1).unwrap().is_some());
}

#[test]
fn should_find_nothing_when_the_pid_belongs_to_a_reaped_child() {
    let mut child = quick();
    let pid = child.id() as i32;
    child.wait().unwrap();
    assert!(sys::stat(pid).unwrap().is_none());
}

#[test]
fn should_list_own_pid_when_listing_processes() {
    assert!(sys::processes().iter().any(|stat| stat.pid == me()));
}

#[test]
fn should_give_a_nonzero_stable_id_when_reading_the_boot_identity() {
    assert_ne!(sys::boot_id(), 0);
    assert_eq!(sys::boot_id(), sys::boot_id());
}

#[test]
fn should_contain_the_test_binary_when_reading_own_cmdline() {
    let args = sys::cmdline(me()).unwrap();
    let exe = std::env::current_exe().unwrap();
    let name = exe.file_name().unwrap().to_string_lossy().into_owned();
    assert!(args[0].ends_with(&name), "{args:?}");
}

#[test]
fn should_match_the_working_directory_when_reading_own_cwd() {
    let cwd = sys::cwd(me()).unwrap().canonicalize().unwrap();
    assert_eq!(
        cwd,
        std::env::current_dir().unwrap().canonicalize().unwrap()
    );
}

#[test]
fn should_contain_path_when_reading_own_environ() {
    let environ = sys::environ(me()).unwrap();
    assert!(
        environ
            .split(|b| *b == 0)
            .any(|entry| entry.len() > 5 && entry[..5].eq_ignore_ascii_case(b"PATH="))
    );
}

#[test]
fn should_hand_back_the_arguments_of_a_child_when_it_is_running() {
    let mut child = sleeper();
    std::thread::sleep(Duration::from_millis(100));
    let args = sys::cmdline(child.id() as i32);
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(args.unwrap(), SLEEPER);
}

#[tokio::test]
async fn should_signal_the_watch_within_a_second_when_the_process_is_killed() {
    let mut child = sleeper();
    let pid = child.id() as i32;
    let starttime = sys::stat(pid).unwrap().unwrap().starttime;
    let watch = sys::watch_exit(pid, starttime).unwrap();
    child.kill().unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(1), watch.exited()).await;
    child.wait().unwrap();
    assert!(ready.is_ok_and(|ready| ready.is_ok()));
}

#[tokio::test]
async fn should_refuse_a_watch_when_the_pid_is_reaped() {
    let mut child = sleeper();
    let pid = child.id() as i32;
    let starttime = sys::stat(pid).unwrap().unwrap().starttime;
    child.kill().unwrap();
    child.wait().unwrap();
    // Windows keeps a process that has exited for as long as a handle to it is open.
    drop(child);
    assert!(sys::watch_exit(pid, starttime).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn should_refuse_or_fire_a_watch_when_the_child_is_an_unreaped_zombie() {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = child.id() as i32;
    let starttime = sys::stat(pid).unwrap().unwrap().starttime;
    std::thread::sleep(Duration::from_millis(200));
    let watch = sys::watch_exit(pid, starttime);
    if let Some(watch) = &watch {
        let ready = tokio::time::timeout(Duration::from_secs(1), watch.exited()).await;
        assert!(ready.is_ok_and(|ready| ready.is_ok()));
    }
    child.wait().unwrap();
}

#[tokio::test]
async fn should_refuse_a_watch_when_the_start_token_differs() {
    let mut child = sleeper();
    let pid = child.id() as i32;
    let starttime = sys::stat(pid).unwrap().unwrap().starttime;
    let watch = sys::watch_exit(pid, starttime + 1);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(watch.is_none());
}

#[test]
fn should_name_a_directory_when_asking_for_a_runtime_base() {
    if let Some(base) = sys::runtime_base() {
        assert!(base.is_dir());
    }
}

#[test]
fn should_give_a_host_name_when_asking_for_it() {
    assert!(!sys::hostname().is_empty());
}

#[test]
fn should_lower_only_the_calling_thread_when_lowering_priority() {
    std::thread::spawn(|| {
        sys::lower_thread_priority();
        #[cfg(target_os = "macos")]
        {
            // SAFETY: this matches the declaration in <pthread/qos.h>.
            unsafe extern "C" {
                fn pthread_get_qos_class_np(
                    thread: libc::pthread_t,
                    class: *mut u32,
                    relative: *mut i32,
                ) -> i32;
            }
            let (mut class, mut relative) = (0u32, 0i32);
            // SAFETY: `pthread_self` is the live calling thread and both out-pointers are local integers.
            let result = unsafe {
                pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative)
            };
            assert_eq!((result, class), (0, 0x11));
        }
    })
    .join()
    .unwrap();
}

#[test]
fn should_round_trip_every_state_through_its_letter() {
    for letter in "RSDZTtXKWPI".chars() {
        assert_eq!(sys::ProcState::from_char(letter).unwrap().to_char(), letter);
    }
    assert_eq!(sys::ProcState::from_char('?'), None);
}

#[cfg(target_os = "macos")]
#[test]
fn should_match_the_start_time_ps_reports_when_reading_a_child_stat() {
    let mut child = sleeper();
    let stat = sys::stat(child.id() as i32).unwrap().unwrap();
    let lstart = Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &child.id().to_string()])
        .env("TZ", "UTC")
        .env("LC_ALL", "C")
        .output();
    // A sandbox may refuse to run ps, which is setuid root.
    let lstart = match lstart {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("skipped: ps could not run here: {error}");
            child.kill().unwrap();
            child.wait().unwrap();
            return;
        }
        lstart => lstart.unwrap(),
    };
    let lstart = String::from_utf8_lossy(&lstart.stdout).trim().to_owned();
    let date = Command::new("/bin/date")
        .args(["-j", "-f", "%a %b %e %T %Y", &lstart, "+%s"])
        .env("TZ", "UTC")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let ps_seconds: u64 = String::from_utf8_lossy(&date.stdout)
        .trim()
        .parse()
        .unwrap();
    let ours = stat.starttime / 1_000_000;
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        ours.abs_diff(ps_seconds) <= 1,
        "ours {ours} ps {ps_seconds} from {lstart}"
    );
}

#[cfg(any(target_os = "macos", windows))]
fn pids(list: &[i32]) -> std::collections::HashSet<i32> {
    list.iter().copied().collect()
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn should_report_the_pid_when_it_holds_a_tcp_listener() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    assert_eq!(sys::listening(&[me()]), pids(&[me()]));
    drop(listener);
}

#[cfg(target_os = "macos")]
#[test]
fn should_report_the_pid_when_it_holds_a_unix_listener() {
    let dir = common::scratch_dir(format!("sb-listen-{}", me()));
    let listener = std::os::unix::net::UnixListener::bind(dir.join("s.sock")).unwrap();
    assert_eq!(sys::listening(&[me()]), pids(&[me()]));
    drop(listener);
}

#[cfg(target_os = "macos")]
#[test]
fn should_not_report_the_pid_when_a_tcp_socket_is_connected_but_not_listening() {
    let child = Command::new("python3")
        .args(["-I", "-c", "import socket, time\ns = socket.socket()\ns.bind(('127.0.0.1', 0))\ns.listen()\nprint(s.getsockname()[1], flush=True)\ntime.sleep(30)\n"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn();
    let mut child = child.unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let client =
        std::net::TcpStream::connect(("127.0.0.1", line.trim().parse::<u16>().unwrap())).unwrap();
    assert!(sys::listening(&[me()]).is_empty());
    assert_eq!(
        sys::listening(&[child.id() as i32]),
        pids(&[child.id() as i32])
    );
    drop(client);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn should_return_an_empty_set_when_the_pid_does_not_exist() {
    assert!(sys::listening(&[i32::MAX - 1, -1, 0]).is_empty());
}

#[cfg(target_os = "linux")]
fn unix_fixture() -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tmux/unix.txt"),
    )
    .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn should_find_only_listening_filesystem_sockets_when_parsing_the_unix_table() {
    let listeners = sys::linux::parse_unix_listeners(&unix_fixture());
    assert_eq!(listeners.len(), 3);
    assert_eq!(
        listeners[&33036928],
        std::path::Path::new("/tmp/scrubbed/t.sock")
    );
    assert_eq!(
        listeners[&33037001],
        std::path::Path::new("/tmp/with space/s.sock")
    );
    assert!(!listeners.contains_key(&33036999));
    assert!(!listeners.contains_key(&33037000));
}

#[cfg(target_os = "linux")]
#[test]
fn should_return_no_listeners_when_the_unix_table_is_malformed() {
    assert!(sys::linux::parse_unix_listeners("").is_empty());
    assert!(sys::linux::parse_unix_listeners("header\nnot a table row\n\n\u{0}\n").is_empty());
}

#[test]
fn should_say_this_process_is_ours_when_comparing_users() {
    assert_eq!(sys::same_user(me()), Some(true));
    let mut child = sleeper();
    let same = sys::same_user(child.id() as i32);
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(same, Some(true));
}

#[test]
fn should_not_say_a_missing_process_is_ours_when_comparing_users() {
    assert_ne!(sys::same_user(i32::MAX - 1), Some(true));
    assert_ne!(sys::same_user(-1), Some(true));
}

#[test]
fn should_fill_the_buffer_differently_each_time_when_asking_for_random_bytes() {
    let (mut first, mut second) = ([0u8; 32], [0u8; 32]);
    sys::random_bytes(&mut first).unwrap();
    sys::random_bytes(&mut second).unwrap();
    assert_ne!(first, [0u8; 32]);
    assert_ne!(first, second);
    sys::random_bytes(&mut []).unwrap();
}

#[test]
fn should_tell_two_files_apart_when_stamping_them() {
    let dir = common::scratch_dir(format!("sb-stamp ü {}", me()));
    let (one, two) = (dir.join("one"), dir.join("two"));
    std::fs::write(&one, "same").unwrap();
    std::fs::write(&two, "same").unwrap();
    let first = sys::file_stamp(&one).unwrap();
    assert_eq!(first.identity, sys::file_stamp(&one).unwrap().identity);
    assert_ne!(first.identity, 0);
    assert_ne!(first.identity, sys::file_stamp(&two).unwrap().identity);
    assert_eq!(first.len, 4);
    assert!(sys::file_stamp(&dir.join("missing")).is_none());
    assert!(sys::file_stamp(&dir).is_some());
}

#[test]
fn should_change_the_identity_when_a_file_is_replaced_by_rename() {
    let dir = common::scratch_dir(format!("sb-replace-{}", me()));
    let (feed, next) = (dir.join("feed"), dir.join("feed.tmp"));
    std::fs::write(&feed, "a").unwrap();
    let before = sys::file_stamp(&feed).unwrap();
    std::fs::write(&next, "b").unwrap();
    std::fs::rename(&next, &feed).unwrap();
    assert_ne!(before.identity, sys::file_stamp(&feed).unwrap().identity);
}

#[test]
fn should_create_a_private_file_once_when_the_path_is_free() {
    let dir = common::scratch_dir(format!("sb private ü {}", me()));
    sys::private_dir(&dir).unwrap();
    let path = dir.join("token file");
    {
        let mut file = sys::private_file(&path).unwrap();
        file.write_all(b"secret").unwrap();
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"secret");
    let again = sys::private_file(&path).unwrap_err();
    assert_eq!(again.kind(), std::io::ErrorKind::AlreadyExists);
}

#[test]
fn should_create_every_missing_parent_when_making_private_directories() {
    let dir = common::scratch_dir(format!("sb-dirs-{}", me()));
    let deep = dir.join("a b").join("ç").join("d");
    sys::private_dirs_create(&deep).unwrap();
    assert!(deep.is_dir());
    sys::private_dirs_create(&deep).unwrap();
    sys::private_dir(&deep).unwrap();
    std::fs::write(deep.join("inside"), "x").unwrap();
    assert_eq!(std::fs::read(deep.join("inside")).unwrap(), b"x");
}

#[test]
fn should_take_the_last_component_when_naming_a_program() {
    assert_eq!(sys::program_name("/usr/local/bin/claude"), "claude");
    assert_eq!(sys::program_name("claude"), "claude");
    assert_eq!(sys::program_name(""), "");
    #[cfg(windows)]
    assert_eq!(sys::program_name(r"C:\Program Files\x\Codex.EXE"), "Codex");
}

#[tokio::test]
async fn should_run_the_command_through_the_shell_when_it_has_quotes_and_operators() {
    let output = sys::shell_command("echo one&& echo \"two words\"")
        .output()
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("one"), "{text}");
    assert!(text.contains("two words"), "{text}");
}

#[tokio::test]
async fn should_kill_the_command_and_what_it_started_when_killing_the_group() {
    let script = SLEEPER.join(" ");
    let mut shell = sys::shell_command(&format!("{script} & {script}"));
    shell.stdin(Stdio::null()).stdout(Stdio::null());
    let (mut child, group) = sys::spawn_group(&mut shell).unwrap();
    let shell_pid = child.id().unwrap() as i32;
    let started = |pid: i32| {
        sys::processes()
            .iter()
            .filter(|stat| stat.ppid == pid)
            .map(|stat| stat.pid)
            .collect::<Vec<_>>()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut inner = started(shell_pid);
    while inner.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the shell started nothing"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        inner = started(shell_pid);
    }
    group.kill();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    assert!(status.is_ok(), "the shell outlived its group");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while inner.iter().any(|pid| {
        sys::stat(*pid).unwrap().is_some_and(|stat| {
            !matches!(stat.state, sys::ProcState::Zombie | sys::ProcState::Dead)
        })
    }) {
        assert!(
            std::time::Instant::now() < deadline,
            "a grandchild outlived its group"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    const SYSTEM_PID: i32 = 4;

    fn icacls(path: &std::path::Path) -> String {
        let output = Command::new("icacls").arg(path).output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn assert_owner_only(path: &std::path::Path) {
        let listing = icacls(path);
        let user = std::env::var("USERNAME").unwrap();
        // A directory lists the entry twice: for itself and for what it will hold.
        let entries: Vec<&str> = listing.lines().filter(|line| line.contains(":(")).collect();
        assert!(!entries.is_empty(), "{listing}");
        for entry in entries {
            assert!(
                entry
                    .to_lowercase()
                    .contains(&format!("\\{}:(", user.to_lowercase())),
                "{listing}"
            );
            assert!(entry.contains("(F)"), "{listing}");
        }
    }

    #[test]
    fn should_admit_only_the_owner_when_creating_private_files_and_directories() {
        let dir = common::scratch_dir(format!("sb acl ü {}", me()));
        sys::private_dir(&dir).unwrap();
        assert_owner_only(&dir);
        drop(sys::private_file(&dir.join("token")).unwrap());
        assert_owner_only(&dir.join("token"));
        std::fs::write(dir.join("plain"), "x").unwrap();
        assert_owner_only(&dir.join("plain"));
        let deep = dir.join("made").join("here");
        sys::private_dirs_create(&deep).unwrap();
        assert_owner_only(&deep);
    }

    #[test]
    fn should_leave_an_existing_parent_alone_when_creating_private_directories() {
        let dir = common::scratch_dir(format!("sb-acl-parent-{}", me()));
        let before = icacls(&dir).lines().filter(|l| l.contains(":(")).count();
        sys::private_dirs_create(&dir.join("child")).unwrap();
        let after = icacls(&dir).lines().filter(|l| l.contains(":(")).count();
        assert_eq!(before, after);
        assert_owner_only(&dir.join("child"));
    }

    #[test]
    fn should_use_the_creation_time_when_reporting_when_a_process_started() {
        let stat = sys::stat(me()).unwrap().unwrap();
        let started = sys::started_ms(stat.starttime).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        assert!(
            started <= now && now - started < 3_600_000,
            "{started} {now}"
        );
    }

    #[test]
    fn should_answer_none_when_the_process_may_not_be_opened() {
        assert!(sys::cwd(SYSTEM_PID).is_none());
        assert!(sys::environ(SYSTEM_PID).is_none());
        assert_ne!(sys::same_user(SYSTEM_PID), Some(true));
        assert!(sys::watch_exit(SYSTEM_PID, 1).is_none());
        let system = sys::stat(SYSTEM_PID).unwrap().unwrap();
        assert_eq!(system.comm, "system");
        assert_eq!(system.tty, 0);
    }

    #[test]
    fn should_answer_none_when_the_process_does_not_exist() {
        for pid in [i32::MAX - 1, -1] {
            assert!(sys::stat(pid).unwrap().is_none());
            assert!(sys::cwd(pid).is_none());
            assert!(sys::cmdline(pid).is_none());
            assert!(sys::environ(pid).is_none());
            assert!(sys::watch_exit(pid, 1).is_none());
        }
    }

    #[test]
    fn should_read_the_directory_arguments_and_environment_when_a_child_uses_odd_names() {
        let dir = common::scratch_dir(format!("sb child ü ペイン {}", me()));
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .current_dir(&dir)
            .env("SB_ODD", "a b=ü \"q\"")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        std::thread::sleep(Duration::from_millis(200));
        let cwd = sys::cwd(pid);
        let environ = sys::environ(pid);
        let stat = sys::stat(pid).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(
            cwd.unwrap().canonicalize().unwrap(),
            dir.canonicalize().unwrap()
        );
        let environ = environ.unwrap();
        assert!(
            environ
                .split(|b| *b == 0)
                .any(|entry| entry == "SB_ODD=a b=ü \"q\"".as_bytes()),
            "{}",
            String::from_utf8_lossy(&environ)
        );
        let stat = stat.unwrap();
        assert_eq!(stat.comm, "ping");
        assert_eq!(stat.ppid, me());
    }

    #[test]
    fn should_split_the_arguments_when_a_child_was_given_quotes_and_spaces() {
        // The child is this test binary, re-run with a marker that makes it wait.
        // libtest reads the odd arguments as filters that match nothing.
        const NAME: &str =
            "windows::should_split_the_arguments_when_a_child_was_given_quotes_and_spaces";
        if std::env::var_os("SB_ARGS_CHILD").is_some() {
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let odd = [
            "--exact",
            NAME,
            "two words",
            "q\"uote",
            "back\\slash\\",
            "ü ペイン",
            "",
        ];
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(odd)
            .env("SB_ARGS_CHILD", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let args = sys::cmdline(child.id() as i32);
        child.kill().unwrap();
        child.wait().unwrap();
        let args = args.unwrap();
        assert_eq!(args[1..], odd);
        assert_eq!(
            sys::program_name(&args[0]),
            sys::program_name(&std::env::current_exe().unwrap().to_string_lossy())
        );
    }

    #[test]
    fn should_run_the_command_and_exit_with_its_code_when_asked_to_exec() {
        // `exec` ends the process, so it runs in a child: this test binary, re-run
        // with a marker that makes it exec `cmd /C exit 7`.
        if std::env::var_os("SB_EXEC_CHILD").is_some() {
            let error = sys::exec(Command::new("cmd").args(["/C", "exit", "7"]));
            panic!("exec returned: {error}");
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "windows::should_run_the_command_and_exit_with_its_code_when_asked_to_exec",
            ])
            .env("SB_EXEC_CHILD", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn should_return_the_error_when_the_command_to_exec_does_not_exist() {
        let error = sys::exec(&mut Command::new("no-such-program-sb"));
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn should_refuse_a_watch_when_the_process_has_exited_but_is_still_held() {
        let mut child = sleeper();
        let pid = child.id() as i32;
        let starttime = sys::stat(pid).unwrap().unwrap().starttime;
        child.kill().unwrap();
        child.wait().unwrap();
        // `child` still holds a handle, so the pid can be opened.
        assert!(sys::watch_exit(pid, starttime).is_none());
    }

    #[tokio::test]
    async fn should_stay_pending_when_the_watched_process_is_alive() {
        let mut child = sleeper();
        let pid = child.id() as i32;
        let starttime = sys::stat(pid).unwrap().unwrap().starttime;
        let watch = sys::watch_exit(pid, starttime).unwrap();
        let early = tokio::time::timeout(Duration::from_millis(200), watch.exited()).await;
        drop(watch);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(early.is_err());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn should_list_only_connected_and_udp_sockets_when_reading_a_process() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let me = std::process::id() as i32;
    let held = sys::sockets(&[me]).remove(&me).unwrap();
    let has = |transport, local, peer| {
        held.contains(&Socket {
            transport,
            local,
            peer,
        })
    };
    assert!(has(
        Transport::Tcp,
        client.local_addr().unwrap(),
        client.peer_addr().unwrap()
    ));
    let none = "0.0.0.0:0".parse().unwrap();
    assert!(has(Transport::Udp, udp.local_addr().unwrap(), none));
    assert!(!has(Transport::Tcp, listener.local_addr().unwrap(), none));
}
