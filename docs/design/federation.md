# Federation stream format

A remote host relays snapshots of its live view as JSON lines over ssh. It does
not relay the hook datagrams, and the lines are not a binary frame.

## Why snapshots

The hub cannot rebuild a remote board from datagrams. Process detection,
placement, focus and transcript state are read on the host itself, several
event kinds have no wire encoding, and a dropped datagram is never corrected.
A snapshot replaces everything the hub knows about that host, so a lost line
costs nothing: the next one resyncs.

## Why JSON

Measured on one host over 21.5 hours:

| Relay | Unit | Count | Per day |
|---|---|---|---|
| Hook datagrams | about 135 B | 16,213 | about 2.2 MB |
| JSON snapshots | about 2.6 KB at 4 sessions | 824 | about 2.2 MB |
| Binary snapshots | about 207 B a row against 590 | 824 | about 0.9 MB |

A binary frame would save about 65% a row, about 1.3 MB a day per host. That
does not pay for a second encoding, and it would lose
`ssh host switchboard stream | jq`.

## Connections that show a row

`switchboard stream` adds `clients` to a row that someone is looking at over mosh or
ssh, and looks again every 2 seconds:

```
"clients": [{"kind": "mosh", "server": "203.0.113.7:60001"},
            {"kind": "ssh", "client": "198.51.100.2:50022", "server": "203.0.113.7:22"}]
```

mosh drops escape sequences it does not know, so the user variable that announces a
session over ssh never arrives. The connection itself is the evidence instead. The host
goes from the agent's tmux pane to the tmux clients that have it on screen, and from each
client up to its `mosh-server` or `sshd`. The hub looks for the same connection among its
own `mosh-client` and `ssh` processes, whose terminals it knows.

- A client shows one row: the agent in the selected pane of the window it is on. An agent
  in another pane of that window is not bound, though it is on screen.
- For mosh, the address is the server's from `SSH_CONNECTION` and the port is the one its
  socket holds. Roaming changes neither.
- A mosh port is used again after its server ends. If two local clients name the same
  port, the newest one wins. A dead client can still match a server that another machine
  started on the same port.
- Nothing matches when an address is rewritten on the way (NAT, a jump host), or when ssh
  shares one connection between logins (`ControlMaster`).
- The host must run Linux, since only there are another process's sockets read. A mosh
  client is found on macOS too; an ssh client only on Linux.
- The addresses go to the hub only. They are not written to either machine's `live.json`.
- A mosh client's key is in its environment, which is never read.

## When to revisit

If the number of hosts, or the rows per host, grows tenfold.
