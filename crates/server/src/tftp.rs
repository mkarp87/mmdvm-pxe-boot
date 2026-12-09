//! Read-only TFTP server (RFC 1350) with the option extensions the Raspberry Pi
//! bootloader uses: blksize (RFC 2348), tsize and timeout (RFC 2349).
//!
//! Each transfer runs on its own ephemeral UDP socket, as the protocol requires.
//! Files are served from the virtual tree in [`crate::vfs`].

use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::time::timeout;

use crate::AppState;

const OP_RRQ: u16 = 1;
const OP_WRQ: u16 = 2;
const OP_DATA: u16 = 3;
const OP_ACK: u16 = 4;
const OP_ERROR: u16 = 5;
const OP_OACK: u16 = 6;

/// Resends of one block before giving up: 15 x the 2 s wait rides out a
/// short WireGuard or Wi-Fi hiccup on a long transfer.
const MAX_RETRIES: u32 = 15;

/// Largest block size a Pi may ask for that we will parse (fits a 1500 MTU).
const MAX_BLKSIZE: usize = 1468;

/// Default block size cap, a site setting. 1024 plus the TFTP, UDP and IP
/// headers stays well under a WireGuard tunnel's 1420-byte MTU; larger blocks
/// get fragmented there and the Pi never receives them. A local LAN can raise it.
pub const DEFAULT_BLKSIZE: i64 = 1024;
pub const BLKSIZE_SETTING: &str = "tftp_blksize";

#[derive(Debug, PartialEq)]
pub struct Request {
    pub opcode: u16,
    pub filename: String,
    pub blksize: Option<usize>,
    pub tsize: bool,
    pub timeout: Option<u64>,
}

pub fn parse_request(buf: &[u8]) -> Option<Request> {
    if buf.len() < 4 {
        return None;
    }
    let opcode = u16::from_be_bytes([buf[0], buf[1]]);
    let mut fields = buf[2..]
        .split(|b| *b == 0)
        .map(|f| String::from_utf8_lossy(f).to_string());
    let filename = fields.next()?;
    let _mode = fields.next()?;
    let mut req = Request {
        opcode,
        filename,
        blksize: None,
        tsize: false,
        timeout: None,
    };
    while let Some(name) = fields.next() {
        if name.is_empty() {
            break;
        }
        let value = fields.next().unwrap_or_default();
        match name.to_ascii_lowercase().as_str() {
            "blksize" => {
                if let Ok(v) = value.parse::<usize>() {
                    // RFC 2348 range; cap at a size that fits a 1500 MTU path with
                    // WireGuard overhead to avoid IP fragmentation.
                    req.blksize = Some(v.clamp(8, MAX_BLKSIZE));
                }
            }
            "tsize" => req.tsize = true,
            "timeout" => {
                if let Ok(v) = value.parse::<u64>() {
                    if (1..=255).contains(&v) {
                        req.timeout = Some(v);
                    }
                }
            }
            _ => {}
        }
    }
    Some(req)
}

fn error_packet(code: u16, msg: &str) -> Vec<u8> {
    let mut p = Vec::with_capacity(5 + msg.len());
    p.extend_from_slice(&OP_ERROR.to_be_bytes());
    p.extend_from_slice(&code.to_be_bytes());
    p.extend_from_slice(msg.as_bytes());
    p.push(0);
    p
}

pub async fn run(state: AppState, bind: SocketAddr, sock: UdpSocket) -> anyhow::Result<()> {
    tracing::info!(%bind, "TFTP listening");
    let mut buf = vec![0u8; 2048];
    loop {
        let (n, peer) = match sock.recv_from(&mut buf).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("tftp recv: {e}");
                continue;
            }
        };
        let Some(req) = parse_request(&buf[..n]) else {
            continue;
        };
        let state = state.clone();
        let local_ip = bind.ip();
        tokio::spawn(async move {
            if let Err(e) = transfer(state, req, peer, local_ip).await {
                tracing::debug!(%peer, "tftp transfer ended: {e}");
            }
        });
    }
}

async fn transfer(
    state: AppState,
    mut req: Request,
    peer: SocketAddr,
    local_ip: std::net::IpAddr,
) -> anyhow::Result<()> {
    let sock = UdpSocket::bind(SocketAddr::new(local_ip, 0)).await?;
    sock.connect(peer).await?;

    if req.opcode == OP_WRQ {
        sock.send(&error_packet(2, "read only")).await?;
        return Ok(());
    }
    if req.opcode != OP_RRQ {
        sock.send(&error_packet(4, "illegal operation")).await?;
        return Ok(());
    }

    let cap = state
        .db
        .setting_i64(BLKSIZE_SETTING, DEFAULT_BLKSIZE)
        .clamp(512, MAX_BLKSIZE as i64) as usize;
    let requested_blksize = req.blksize;
    req.blksize = req.blksize.map(|b| b.min(cap));
    let st = state.clone();
    let name = req.filename.clone();
    let ip = peer.ip().to_string();
    let serial = crate::vfs::split_serial(&name).0.unwrap_or_default();
    let data = tokio::task::spawn_blocking(move || crate::vfs::read(&st, &name)).await?;
    let Some(data) = data else {
        tracing::info!(%peer, file = %req.filename, "tftp not found");
        state
            .db
            .log_boot(&ip, &serial, "tftp", &req.filename, 0, 0, "not found", "");
        sock.send(&error_packet(1, "file not found")).await?;
        return Ok(());
    };
    tracing::info!(%peer, file = %req.filename, bytes = data.len(), "tftp send");

    let total = data.len();
    let mut offset = 0usize;
    let row = state.db.log_boot(
        &ip,
        &serial,
        "tftp",
        &req.filename,
        0,
        total,
        "sending",
        "in progress",
    );
    let progress = |bytes: usize| state.db.boot_progress_bytes(row, bytes);
    let end = send_file(&sock, &req, &data, &mut offset, &progress).await;
    let asked = format!(
        "requested blksize={} negotiated blksize={} tsize={} timeout={}",
        requested_blksize.map_or("-".into(), |b| b.to_string()),
        req.blksize.map_or("-".into(), |b| b.to_string()),
        req.tsize,
        req.timeout.map_or("-".into(), |t| t.to_string())
    );
    let log = |bytes: usize, result: &str, note: String| {
        state.db.update_boot(row, bytes, result, &note);
    };
    match end {
        Ok(End::Complete) => log(total, "sent", String::new()),
        // The Pi 3B+ asks for the size first and then asks again: not a problem.
        Ok(End::Probe) => log(
            0,
            "size check",
            "the Pi asked for the size only (normal)".into(),
        ),
        Ok(End::Aborted(msg)) => log(
            offset,
            "aborted",
            format!(
                "the Pi stopped the transfer after {offset} of {total} bytes; its error: {msg} ({asked})"
            ),
        ),
        Err(e) => log(
            offset,
            "timeout",
            format!("no reply from the Pi after {offset} of {total} bytes ({e}; {asked})"),
        ),
    }
    Ok(())
}

enum End {
    Complete,
    /// The client read the size and hung up, as the Pi 3B+ does.
    Probe,
    Aborted(String),
}

async fn send_file(
    sock: &UdpSocket,
    req: &Request,
    data: &[u8],
    offset: &mut usize,
    progress: &(dyn Fn(usize) + Sync),
) -> anyhow::Result<End> {
    let mut reported = tokio::time::Instant::now();
    let blksize = req.blksize.unwrap_or(512);
    let wait = Duration::from_secs(req.timeout.unwrap_or(2));
    let mut rx = vec![0u8; 1024];

    // Option negotiation.
    if req.blksize.is_some() || req.tsize || req.timeout.is_some() {
        let mut oack = OP_OACK.to_be_bytes().to_vec();
        let mut opt = |k: &str, v: String| {
            oack.extend_from_slice(k.as_bytes());
            oack.push(0);
            oack.extend_from_slice(v.as_bytes());
            oack.push(0);
        };
        if let Some(b) = req.blksize {
            opt("blksize", b.to_string());
        }
        if req.tsize {
            opt("tsize", data.len().to_string());
        }
        if let Some(t) = req.timeout {
            opt("timeout", t.to_string());
        }
        if let Reply::Error(msg) = send_and_wait(sock, &oack, 0, wait, &mut rx).await? {
            if req.tsize && msg.starts_with("code 0 ") {
                return Ok(End::Probe);
            }
            return Ok(End::Aborted(msg));
        }
    }

    let mut block: u16 = 1;
    loop {
        let end = (*offset + blksize).min(data.len());
        let mut pkt = Vec::with_capacity(4 + end - *offset);
        pkt.extend_from_slice(&OP_DATA.to_be_bytes());
        pkt.extend_from_slice(&block.to_be_bytes());
        pkt.extend_from_slice(&data[*offset..end]);
        if let Reply::Error(msg) = send_and_wait(sock, &pkt, block, wait, &mut rx).await? {
            return Ok(End::Aborted(msg));
        }
        let sent = end - *offset;
        *offset = end;
        if reported.elapsed() >= Duration::from_secs(2) {
            progress(*offset);
            reported = tokio::time::Instant::now();
        }
        if sent < blksize {
            return Ok(End::Complete);
        }
        block = block.wrapping_add(1);
    }
}

enum Reply {
    Ack,
    /// The client sent an ERROR packet: its code and message.
    Error(String),
}

/// Sends `pkt` and waits for an ACK of `block`. Returns the client's ERROR if
/// it aborted. Retransmits on timeout.
async fn send_and_wait(
    sock: &UdpSocket,
    pkt: &[u8],
    block: u16,
    wait: Duration,
    rx: &mut [u8],
) -> anyhow::Result<Reply> {
    for _ in 0..MAX_RETRIES {
        sock.send(pkt).await?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                break;
            }
            match timeout(left, sock.recv(rx)).await {
                Err(_) => break, // timed out: retransmit
                Ok(Err(e)) => return Err(e.into()),
                Ok(Ok(n)) if n >= 4 => {
                    let op = u16::from_be_bytes([rx[0], rx[1]]);
                    let b = u16::from_be_bytes([rx[2], rx[3]]);
                    if op == OP_ERROR {
                        let text = String::from_utf8_lossy(&rx[4..n])
                            .trim_end_matches('\0')
                            .to_string();
                        return Ok(Reply::Error(format!("code {b} \"{text}\"")));
                    }
                    if op == OP_ACK && b == block {
                        return Ok(Reply::Ack);
                    }
                    // Duplicate or stale ACK: keep waiting.
                }
                Ok(Ok(_)) => {}
            }
        }
    }
    anyhow::bail!("no ACK for block {block}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rrq(name: &str, opts: &[(&str, &str)]) -> Vec<u8> {
        let mut p = OP_RRQ.to_be_bytes().to_vec();
        p.extend_from_slice(name.as_bytes());
        p.push(0);
        p.extend_from_slice(b"octet\0");
        for (k, v) in opts {
            p.extend_from_slice(k.as_bytes());
            p.push(0);
            p.extend_from_slice(v.as_bytes());
            p.push(0);
        }
        p
    }

    #[test]
    fn parses_options() {
        let r = parse_request(&rrq(
            "9f3a21c7/start4.elf",
            &[("tsize", "0"), ("blksize", "1468")],
        ))
        .unwrap();
        assert_eq!(r.filename, "9f3a21c7/start4.elf");
        assert!(r.tsize);
        assert_eq!(r.blksize, Some(MAX_BLKSIZE));
        let r = parse_request(&rrq("bootcode.bin", &[])).unwrap();
        assert_eq!(r.blksize, None);
        assert!(parse_request(b"\0").is_none());
    }
}
