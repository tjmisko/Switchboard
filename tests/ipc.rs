mod common;

use std::{path::PathBuf, time::Duration};
use switchboard::{ipc, wire::MAX_RECORD};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const SOON: Duration = Duration::from_secs(5);

fn dir(name: &str) -> PathBuf {
    common::scratch_dir(format!("sbi-{}-{name}", std::process::id()))
}

async fn next(socket: &ipc::Datagram) -> Vec<u8> {
    let mut bytes = vec![0u8; MAX_RECORD + 1];
    let n = tokio::time::timeout(SOON, socket.recv(&mut bytes))
        .await
        .expect("a record in time")
        .unwrap();
    bytes.truncate(n);
    bytes
}

fn send(bytes: &[u8], target: &std::path::Path) -> std::io::Result<()> {
    let sender = ipc::record_sender()?;
    ipc::send_record(&sender, bytes, target, SOON)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_deliver_each_record_whole_and_in_order_when_one_sender_sends_several() {
    let path = dir("order").join("hooks.sock");
    let socket = ipc::bind_datagram(&path).unwrap();
    let records = [
        vec![1u8],
        vec![2u8; 5000],
        vec![3u8; MAX_RECORD - 16],
        vec![4u8; 2],
    ];
    for record in &records {
        send(record, &path).unwrap();
        assert_eq!(&next(&socket).await, record);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn should_deliver_records_in_send_order_when_each_send_finishes_before_the_next() {
    let path = dir("sequence").join("hooks.sock");
    let socket = ipc::bind_datagram(&path).unwrap();
    let sent: Vec<Vec<u8>> = (0..300u32).map(|n| n.to_le_bytes().to_vec()).collect();
    // A Linux socket may queue only 10 records, so read while sending.
    let records = sent.clone();
    let sender = std::thread::spawn(move || {
        for record in &records {
            send(record, &path).unwrap();
        }
    });
    let mut received = Vec::new();
    for _ in &sent {
        received.push(next(&socket).await);
    }
    sender.join().unwrap();
    assert_eq!(received, sent);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_deliver_a_record_when_the_endpoint_path_has_spaces_and_other_scripts() {
    let path = dir("odd name ü ペイン").join("hooks.sock");
    let socket = ipc::bind_datagram(&path).unwrap();
    send(b"hello", &path).unwrap();
    assert_eq!(next(&socket).await, b"hello");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_deliver_a_record_when_the_endpoint_path_is_long() {
    // A Unix socket path is capped near 100 bytes, so only the file name is long there.
    let name = if cfg!(windows) { 180 } else { 20 };
    let path = dir("long").join(format!("{}.sock", "h".repeat(name)));
    let socket = ipc::bind_datagram(&path).unwrap();
    send(b"hello", &path).unwrap();
    assert_eq!(next(&socket).await, b"hello");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn should_deliver_every_record_when_many_senders_send_at_once() {
    let path = dir("burst").join("hooks.sock");
    let socket = ipc::bind_datagram(&path).unwrap();
    let (senders, each) = (8u8, 50u8);
    let threads: Vec<_> = (0..senders)
        .map(|sender| {
            let path = path.clone();
            std::thread::spawn(move || {
                for record in 0..each {
                    send(&[sender, record], &path).unwrap();
                }
            })
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..u32::from(senders) * u32::from(each) {
        assert!(seen.insert(next(&socket).await), "a record arrived twice");
    }
    for thread in threads {
        thread.join().unwrap();
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_show_a_record_as_too_long_when_it_is_over_the_limit() {
    let path = dir("oversize").join("hooks.sock");
    let socket = ipc::bind_datagram(&path).unwrap();
    send(&vec![9u8; MAX_RECORD + 1], &path).unwrap();
    assert!(next(&socket).await.len() > MAX_RECORD);
    send(b"after", &path).unwrap();
    assert_eq!(next(&socket).await, b"after");
}

#[tokio::test]
async fn should_fail_at_once_when_no_daemon_serves_the_endpoint() {
    let path = dir("absent").join("hooks.sock");
    let started = std::time::Instant::now();
    let error = send(b"x", &path).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
    assert!(started.elapsed() < Duration::from_secs(1));
    let sender = ipc::record_sender().unwrap();
    sender.set_nonblocking(true).unwrap();
    assert!(sender.send(b"x", &path).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_pass_records_through_a_pair_when_no_endpoint_is_bound() {
    let (sender, receiver) = ipc::datagram_pair().unwrap();
    // macOS caps a datagram on a socket pair near 2 KiB.
    sender.send(b"one").await.unwrap();
    sender.send(&[5u8; 1500]).await.unwrap();
    assert_eq!(next(&receiver).await, b"one");
    assert_eq!(next(&receiver).await.len(), 1500);
}

async fn serve_one_line(listener: &ipc::CommandListener) {
    let (reader, mut writer) = listener.accept().await.unwrap().into_split();
    let mut line = String::new();
    BufReader::new(reader).read_line(&mut line).await.unwrap();
    writer
        .write_all(format!("got {}", line.trim_end()).as_bytes())
        .await
        .unwrap();
    writer.shutdown().await.unwrap();
}

async fn ask(path: &std::path::Path, line: &str) -> String {
    let (mut reader, mut writer) = ipc::command_client(path).await.unwrap().into_split();
    writer.write_all(line.as_bytes()).await.unwrap();
    writer.write_all(b"\n").await.unwrap();
    writer.flush().await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(SOON, reader.read_to_string(&mut reply))
        .await
        .expect("a reply in time")
        .unwrap();
    reply
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_answer_one_line_with_one_reply_then_close_when_a_command_is_sent() {
    let path = dir("commands ü").join("commands.sock");
    let listener = ipc::bind_commands(&path).unwrap();
    let server = tokio::spawn(async move {
        loop {
            serve_one_line(&listener).await;
        }
    });
    assert_eq!(ask(&path, "next").await, "got next");
    assert_eq!(ask(&path, "focus 12:34").await, "got focus 12:34");
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn should_answer_every_client_when_several_send_commands_at_once() {
    let path = dir("many").join("commands.sock");
    let listener = std::sync::Arc::new(ipc::bind_commands(&path).unwrap());
    let server = tokio::spawn(async move {
        loop {
            let (reader, mut writer) = listener.accept().await.unwrap().into_split();
            tokio::spawn(async move {
                let mut line = String::new();
                BufReader::new(reader).read_line(&mut line).await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                let _ = writer.write_all(line.trim_end().as_bytes()).await;
                let _ = writer.shutdown().await;
            });
        }
    });
    let clients: Vec<_> = (0..16)
        .map(|n| {
            let path = path.clone();
            tokio::spawn(async move { (n, ask(&path, &format!("client {n}")).await) })
        })
        .collect();
    for client in clients {
        let (n, reply) = client.await.unwrap();
        assert_eq!(reply, format!("client {n}"));
    }
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_keep_serving_when_a_client_leaves_without_sending() {
    let path = dir("leaver").join("commands.sock");
    let listener = ipc::bind_commands(&path).unwrap();
    let server = tokio::spawn(async move {
        loop {
            let (reader, mut writer) = listener.accept().await.unwrap().into_split();
            let mut line = String::new();
            if BufReader::new(reader)
                .read_line(&mut line)
                .await
                .unwrap_or(0)
                == 0
            {
                continue;
            }
            let _ = writer.write_all(line.trim_end().as_bytes()).await;
            let _ = writer.shutdown().await;
        }
    });
    drop(ipc::command_client(&path).await.unwrap());
    let (_, mut half) = ipc::command_client(&path).await.unwrap().into_split();
    half.write_all(b"cut off mid").await.unwrap();
    drop(half);
    assert_eq!(ask(&path, "still here").await, "still here");
    server.abort();
}

#[tokio::test]
async fn should_fail_to_connect_when_no_daemon_serves_commands() {
    let path = dir("nocommands").join("commands.sock");
    let error = ipc::command_client(&path).await.err().unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_refuse_a_second_live_endpoint_when_one_is_being_served() {
    let path = dir("live").join("live.sock");
    let first = ipc::bind_live(&path).unwrap();
    let client = tokio::spawn({
        let path = path.clone();
        async move { ipc::live_client(&path).await.unwrap() }
    });
    let (_, mut writer) = first.accept().await.unwrap();
    writer.write_all(b"{\"version\":1}\n").await.unwrap();
    writer.flush().await.unwrap();
    let (reader, _keep) = client.await.unwrap();
    let mut line = String::new();
    tokio::time::timeout(SOON, BufReader::new(reader).read_line(&mut line))
        .await
        .expect("a line in time")
        .unwrap();
    assert_eq!(line, "{\"version\":1}\n");
    let error = ipc::bind_live(&path).err().unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse, "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn should_bind_the_live_endpoint_again_when_the_first_daemon_is_gone() {
    let path = dir("again").join("live.sock");
    drop(ipc::bind_live(&path).unwrap());
    common::within(SOON, || ipc::bind_live(&path).is_ok());
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::io::Write;

    fn raw_client(path: &std::path::Path) -> std::fs::File {
        let name = ipc::pipe_name(path);
        let deadline = std::time::Instant::now() + SOON;
        loop {
            match std::fs::OpenOptions::new().write(true).open(&name) {
                Ok(pipe) => return pipe,
                Err(error) if std::time::Instant::now() < deadline => {
                    assert_eq!(error.raw_os_error(), Some(231), "{error}");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn frame(bytes: &[u8]) -> Vec<u8> {
        let mut frame = (bytes.len() as u32).to_le_bytes().to_vec();
        frame.extend(bytes);
        frame
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_drop_the_record_when_the_sender_disconnects_mid_message() {
        let path = dir("cut").join("hooks.sock");
        let socket = ipc::bind_datagram(&path).unwrap();
        let mut cut = raw_client(&path);
        cut.write_all(&frame(&[7u8; 100])[..40]).unwrap();
        drop(cut);
        let mut header_only = raw_client(&path);
        header_only.write_all(&[9, 0]).unwrap();
        drop(header_only);
        send(b"whole", &path).unwrap();
        assert_eq!(next(&socket).await, b"whole");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_keep_receiving_when_a_sender_connects_and_stays_silent() {
        let path = dir("silent").join("hooks.sock");
        let socket = ipc::bind_datagram(&path).unwrap();
        let _silent = raw_client(&path);
        send(b"one", &path).unwrap();
        send(b"two", &path).unwrap();
        assert_eq!(next(&socket).await, b"one");
        assert_eq!(next(&socket).await, b"two");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_deliver_each_frame_when_one_connection_carries_several() {
        let path = dir("frames").join("events.sock");
        let socket = ipc::bind_datagram(&path).unwrap();
        let mut pipe = raw_client(&path);
        let mut both = frame(b"first");
        both.extend(frame(b""));
        both.extend(frame(b"third"));
        pipe.write_all(&both).unwrap();
        assert_eq!(next(&socket).await, b"first");
        assert_eq!(next(&socket).await, b"");
        assert_eq!(next(&socket).await, b"third");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_name_the_sending_process_when_receiving_with_the_sender() {
        let path = dir("sender").join("events.sock");
        let socket = ipc::bind_datagram(&path).unwrap();
        socket.pass_credentials().unwrap();
        send(b"report", &path).unwrap();
        let mut bytes = [0u8; 64];
        let (n, sender) = tokio::time::timeout(SOON, socket.recv_with_sender(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes[..n], b"report");
        assert_eq!(sender, Some(std::process::id() as i32));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_refuse_a_second_bind_when_the_endpoint_is_being_served() {
        let path = dir("twice").join("hooks.sock");
        let _first = ipc::bind_datagram(&path).unwrap();
        let error = ipc::bind_datagram(&path).err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse, "{error}");
        let commands = dir("twice").join("commands.sock");
        let _first = ipc::bind_commands(&commands).unwrap();
        let error = ipc::bind_commands(&commands).err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse, "{error}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_bind_again_at_once_when_the_first_endpoint_is_dropped_with_senders_connected() {
        let path = dir("rebind").join("hooks.sock");
        let socket = ipc::bind_datagram(&path).unwrap();
        let _silent = raw_client(&path);
        let mut unfinished = raw_client(&path);
        unfinished.write_all(&frame(&[1u8; 64])[..10]).unwrap();
        send(b"queued", &path).unwrap();
        assert_eq!(next(&socket).await, b"queued");
        drop(socket);
        let again = ipc::bind_datagram(&path).unwrap();
        send(b"after", &path).unwrap();
        assert_eq!(next(&again).await, b"after");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_turn_senders_away_when_the_queue_is_full() {
        // The daemon's queue holds 1024 records; one more sender may wait in
        // the listening instance.
        const QUEUE: usize = 1024;
        let path = dir("full").join("hooks.sock");
        let socket = ipc::bind_datagram(&path).unwrap();
        let sending = {
            let path = path.clone();
            std::thread::spawn(move || {
                let sender = ipc::record_sender().unwrap();
                let mut sent = 0;
                let mut busy = Vec::new();
                for n in 0..QUEUE + 40 {
                    let record = (n as u32).to_le_bytes();
                    match ipc::send_record(&sender, &record, &path, Duration::from_millis(20)) {
                        Ok(()) => sent += 1,
                        Err(error) => busy.push(error),
                    }
                }
                (sent, busy)
            })
        };
        let (sent, busy) = tokio::task::spawn_blocking(move || sending.join().unwrap())
            .await
            .unwrap();
        assert!((QUEUE..=QUEUE + 2).contains(&sent), "{sent} sent");
        assert!(!busy.is_empty());
        for error in &busy {
            assert_eq!(error.raw_os_error(), Some(231), "{error}");
        }
        for _ in 0..sent {
            next(&socket).await;
        }
        send(b"room again", &path).unwrap();
        assert_eq!(next(&socket).await, b"room again");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_name_the_pipe_and_say_who_may_hold_it_when_the_name_is_taken() {
        let path = dir("taken").join("events.sock");
        let _first = ipc::bind_datagram(&path).unwrap();
        let error = ipc::bind_live(&path).err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse, "{error}");
        let message = error.to_string();
        assert!(message.contains("events.sock"), "{message}");
        assert!(message.contains("another program"), "{message}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_refuse_a_record_when_it_cannot_fit_the_pipe() {
        let path = dir("huge").join("hooks.sock");
        let _socket = ipc::bind_datagram(&path).unwrap();
        let error = send(&vec![0u8; MAX_RECORD + 4096], &path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn should_admit_only_the_owner_when_the_pipe_is_created() {
        let path = dir("acl").join("hooks.sock");
        let _socket = ipc::bind_datagram(&path).unwrap();
        // PowerShell lists the pipe's access rules: one, for this user.
        let script = format!(
            "$p = [System.IO.Pipes.NamedPipeClientStream]::new('.', '{}', 'Out'); $p.Connect(2000); \
             $p.GetAccessControl().GetAccessRules($true, $true, [System.Security.Principal.NTAccount]) \
             | ForEach-Object {{ $_.IdentityReference.Value }}",
            ipc::pipe_name(&path).trim_start_matches(r"\\.\pipe\")
        );
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&output.stdout);
        let rules: Vec<&str> = listing.lines().filter(|l| !l.trim().is_empty()).collect();
        let user = std::env::var("USERNAME").unwrap().to_lowercase();
        assert_eq!(
            rules.len(),
            1,
            "{listing} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(rules[0].to_lowercase().ends_with(&user), "{listing}");
    }
}
