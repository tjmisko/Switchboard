use serde_json::{Value, json};
use std::{collections::HashMap, net::SocketAddr};
use switchboard::{
    connection::{self, Connection, LocalClient, Screens},
    federation::{Bindings, Hosts, RemoteRow, Screen, Viewer, parse_line, render},
    model::location::Location,
    process::ProcessKey,
    sys::{ProcState, Socket, Stat, Transport},
};

mod common;

const BOOT: &str = "00000000000000000000000000000001";

fn at(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

fn mosh(server: &str) -> Connection {
    Connection::Mosh { server: at(server) }
}

fn ssh(client: &str, server: &str) -> Connection {
    Connection::Ssh {
        client: at(client),
        server: at(server),
    }
}

fn stat(pid: i32, ppid: i32, comm: &str, tty: i32) -> Stat {
    Stat {
        pid,
        ppid,
        tty,
        comm: comm.into(),
        state: ProcState::Sleeping,
        starttime: pid as u64,
    }
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

fn serving(chain: &[(i32, i32, &str)], environ: &str, port: Option<u16>) -> Option<Connection> {
    connection::serving(
        chain[0].0,
        |pid| {
            let (pid, ppid, comm) = chain.iter().find(|(p, ..)| *p == pid)?;
            Some(stat(*pid, *ppid, comm, 5))
        },
        |_| Some(environ.as_bytes().to_vec()),
        |_| {
            port.map(|port| Socket {
                transport: Transport::Udp,
                local: SocketAddr::new(at("0.0.0.0:0").ip(), port),
                peer: at("0.0.0.0:0"),
            })
            .into_iter()
            .collect()
        },
    )
}

const ENVIRON: &str = "A=1\0SSH_CONNECTION=198.51.100.2 50022 203.0.113.7 22\0B=2\0";

#[test]
fn should_name_the_mosh_port_when_a_mosh_server_is_an_ancestor() {
    let chain = [
        (30, 20, "tmux: client"),
        (20, 10, "sh"),
        (10, 1, "mosh-server"),
    ];
    assert_eq!(
        serving(&chain, ENVIRON, Some(60001)),
        Some(mosh("203.0.113.7:60001"))
    );
    assert_eq!(serving(&chain, ENVIRON, None), None);
}

#[test]
fn should_name_both_ends_when_sshd_is_an_ancestor() {
    for sshd in ["sshd", "sshd-session"] {
        assert_eq!(
            serving(&[(30, 10, "tmux: client"), (10, 1, sshd)], ENVIRON, None),
            Some(ssh("198.51.100.2:50022", "203.0.113.7:22"))
        );
    }
}

#[test]
fn should_name_no_connection_when_ssh_connection_is_left_over_from_an_ended_login() {
    assert_eq!(
        serving(&[(30, 10, "zsh"), (10, 1, "tmux: server")], ENVIRON, None),
        None
    );
}

#[test]
fn should_name_no_connection_when_ssh_connection_is_absent_or_malformed() {
    let chain = [(30, 10, "zsh"), (10, 1, "sshd")];
    for environ in [
        "",
        "SSH_CONNECTION=\0",
        "SSH_CONNECTION=198.51.100.2 50022 203.0.113.7\0",
        "SSH_CONNECTION=198.51.100.2 50022 203.0.113.7 22 9\0",
        "SSH_CONNECTION=198.51.100.2 99999 203.0.113.7 22\0",
        "SSH_CONNECTION=box 50022 203.0.113.7 22\0",
    ] {
        assert_eq!(serving(&chain, environ, None), None, "{environ:?}");
    }
}

#[test]
fn should_read_the_last_two_arguments_when_mosh_client_was_started_by_mosh() {
    let started = args(&[
        "mosh-client",
        "-# box -- tmux new-session -A -s 7 |",
        "203.0.113.7",
        "60001",
    ]);
    assert_eq!(
        connection::mosh_target(&started),
        Some(mosh("203.0.113.7:60001"))
    );
    let v6 = args(&["mosh-client", "2001:db8::7", "60002"]);
    assert_eq!(
        connection::mosh_target(&v6),
        Some(mosh("[2001:db8::7]:60002"))
    );
    let mapped = args(&["mosh-client", "::ffff:203.0.113.7", "60001"]);
    assert_eq!(
        connection::mosh_target(&mapped),
        Some(mosh("203.0.113.7:60001"))
    );
}

#[test]
fn should_find_no_target_when_the_mosh_client_arguments_are_odd() {
    for words in [
        &[][..],
        &["mosh-client"],
        &["mosh-client", "-c"],
        &["203.0.113.7", "60001"],
        &["mosh-client", "box", "60001"],
        &["mosh-client", "203.0.113.7", "70000"],
    ] {
        assert_eq!(connection::mosh_target(&args(words)), None, "{words:?}");
    }
}

#[test]
fn should_show_only_the_selected_pane_when_a_session_has_several_windows() {
    let panes = "%1\t$0\t1\t1\n%2\t$0\t1\t0\n%3\t$0\t0\t1\n%4\t$1\t1\t1\n";
    let screens = Screens::parse(panes, "100\t$0\n200\t$0\n");
    assert_eq!(screens.clients("%1"), [100, 200]);
    for (pane, why) in [
        ("%2", "not selected"),
        ("%3", "another window"),
        ("%4", "no client"),
    ] {
        assert!(screens.clients(pane).is_empty(), "{why}");
    }
}

#[test]
fn should_list_the_clients_of_both_sessions_when_they_share_a_window() {
    let screens = Screens::parse("%1\t$0\t1\t1\n%1\t$1\t1\t1\n", "100\t$0\n200\t$1\n");
    assert_eq!(screens.clients("%1"), [100, 200]);
}

#[test]
fn should_show_nothing_when_the_tmux_output_is_malformed() {
    assert_eq!(
        Screens::parse("%1\t$0\t1\n\n", "x\t$0\n$0\n"),
        Screens::default()
    );
}

#[test]
fn should_list_clients_with_a_terminal_when_scanning_this_machine() {
    let stats = [
        stat(10, 1, "mosh-client", 5),
        stat(11, 1, "ssh", 6),
        stat(12, 1, "ssh", 0),
        stat(13, 1, "foot", 7),
    ];
    let mut asked = Vec::new();
    let found = connection::local_clients(
        &stats,
        |_| Some(args(&["mosh-client", "203.0.113.7", "60001"])),
        |pids| {
            asked = pids.to_vec();
            let tcp = Socket {
                transport: Transport::Tcp,
                local: at("[::ffff:198.51.100.2]:50022"),
                peer: at("203.0.113.7:22"),
            };
            HashMap::from([(11, vec![tcp])])
        },
    );
    let found: Vec<(i32, Connection)> = found
        .iter()
        .map(|c| (tty(&c.viewer), c.connection))
        .collect();
    assert_eq!(asked, [11]);
    assert_eq!(
        found,
        [
            (5, mosh("203.0.113.7:60001")),
            (6, ssh("198.51.100.2:50022", "203.0.113.7:22")),
        ]
    );
}

fn tty(viewer: &Viewer) -> i32 {
    viewer.location.tty().unwrap()
}

fn rows(rows: &[(i64, Value)]) -> Vec<RemoteRow> {
    let targets: Vec<Value> = rows
        .iter()
        .map(|(pid, clients)| json!({"pid": pid, "starttime": pid, "boot": BOOT, "status": 2, "clients": clients}))
        .collect();
    remote_rows(targets)
}

fn remote_rows(targets: Vec<Value>) -> Vec<RemoteRow> {
    let line = json!({"v": 2, "version": 1, "hostname": "box", "publisher_pid": 9,
        "publisher_started": 50, "publisher_boot": BOOT, "targets": targets});
    let mut hosts = Hosts::new(&["alpha".to_owned()]);
    hosts.apply(
        "alpha",
        parse_line(line.to_string().as_bytes()).unwrap(),
        1000,
    );
    render(&hosts, &Bindings::default(), &Screen::new(), 1000)
}

fn local(connection: Connection, tty: i32, starttime: u64) -> LocalClient {
    LocalClient {
        connection,
        viewer: Viewer {
            process: ProcessKey {
                pid: tty + 100,
                starttime,
                boot: 1,
            },
            location: Location::Tty(tty),
        },
    }
}

fn shown(rows: &[RemoteRow], clients: &[LocalClient]) -> Vec<(i64, i32)> {
    let mut out: Vec<_> = connection::matches(rows, clients)
        .iter()
        .map(|(key, viewer)| (key.pid, tty(viewer)))
        .collect();
    out.sort_unstable();
    out
}

#[test]
fn should_match_rows_to_local_terminals_when_the_connections_agree() {
    let over_mosh = mosh("203.0.113.7:60001");
    let over_ssh = ssh("198.51.100.2:50022", "203.0.113.7:22");
    let rows = rows(&[
        (1, json!([over_mosh.json()])),
        (2, json!([over_ssh.json()])),
        (3, json!([mosh("203.0.113.7:60009").json()])),
        (4, Value::Null),
    ]);
    assert_eq!(
        shown(&rows, &[local(over_mosh, 5, 10), local(over_ssh, 6, 10)]),
        [(1, 5), (2, 6)]
    );
}

#[test]
fn should_match_every_terminal_when_two_show_the_same_row() {
    let (one, two) = (mosh("203.0.113.7:60001"), mosh("203.0.113.7:60002"));
    let rows = rows(&[(1, json!([one.json(), two.json()]))]);
    assert_eq!(
        shown(&rows, &[local(one, 5, 10), local(two, 6, 20)]),
        [(1, 5), (1, 6)]
    );
}

#[test]
fn should_match_the_outer_agent_when_one_runs_inside_another() {
    let port = mosh("203.0.113.7:60001");
    let mut inner =
        json!({"pid": 1, "starttime": 1, "boot": BOOT, "status": 1, "clients": [port.json()]});
    inner["parent"] = json!({"pid": 2, "starttime": 2, "boot": BOOT});
    let outer =
        json!({"pid": 2, "starttime": 2, "boot": BOOT, "status": 1, "clients": [port.json()]});
    assert_eq!(
        shown(&remote_rows(vec![inner, outer]), &[local(port, 5, 10)]),
        [(2, 5)]
    );
}

#[test]
fn should_not_match_when_another_host_uses_the_same_mosh_port() {
    let rows = rows(&[(1, json!([mosh("203.0.113.7:60001").json()]))]);
    assert!(shown(&rows, &[local(mosh("203.0.113.8:60001"), 5, 10)]).is_empty());
}

#[test]
fn should_pick_the_newest_client_when_a_dead_one_holds_the_same_port() {
    let port = mosh("203.0.113.7:60001");
    let rows = rows(&[(1, json!([port.json()]))]);
    let clients = [local(port, 5, 10), local(port, 6, 20), local(port, 7, 15)];
    assert_eq!(shown(&rows, &clients), [(1, 6)]);
}

#[test]
fn should_ignore_clients_when_the_host_sends_malformed_ones() {
    let good = mosh("203.0.113.7:60001");
    let odd = json!([7, {}, {"kind": "mosh"}, {"kind": "mosh", "server": "box:1"},
        {"kind": "telnet", "server": "203.0.113.7:23"}, {"kind": "ssh", "server": "203.0.113.7:22"},
        good.json()]);
    assert_eq!(connection::parse_clients(&odd), [good]);
    assert!(connection::parse_clients(&json!("x")).is_empty());
    let many = Value::Array(vec![good.json(); 500]);
    assert!(connection::parse_clients(&many).len() <= 16);
}

#[test]
fn should_keep_addresses_out_of_live_json_when_a_host_sends_clients() {
    let rows = rows(&[(1, json!([mosh("203.0.113.7:60001").json()]))]);
    assert_eq!(rows[0].clients.len(), 1);
    assert!(!rows[0].json.to_string().contains("203.0.113.7"));
}
