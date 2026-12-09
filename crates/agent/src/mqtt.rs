//! A minimal MQTT 3.1.1 subscriber for the Pi's local broker (QoS 0 only).
//! Small on purpose: the agent only reads MMDVM-Host's JSON on 127.0.0.1.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

const KEEPALIVE: u16 = 60;

pub struct Subscriber {
    sock: TcpStream,
    last_send: Instant,
}

fn encode_len(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn packet(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut p = vec![kind];
    encode_len(body.len(), &mut p);
    p.extend_from_slice(body);
    p
}

impl Subscriber {
    /// Connects and subscribes to `topics`. Blocks up to a few seconds.
    pub fn connect(addr: &str, client_id: &str, topics: &[&str]) -> io::Result<Self> {
        let sock = TcpStream::connect(addr)?;
        sock.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut s = Subscriber {
            sock,
            last_send: Instant::now(),
        };
        let mut body = Vec::new();
        put_str(&mut body, "MQTT");
        body.push(4); // protocol level 3.1.1
        body.push(0x02); // clean session
        body.extend_from_slice(&KEEPALIVE.to_be_bytes());
        put_str(&mut body, client_id);
        s.send(&packet(0x10, &body))?;
        let (kind, payload) = s.read_packet()?;
        if kind >> 4 != 2 || payload.get(1) != Some(&0) {
            return Err(io::Error::other("broker refused the connection"));
        }
        let mut body = vec![0, 1]; // packet id
        for t in topics {
            put_str(&mut body, t);
            body.push(0); // QoS 0
        }
        s.send(&packet(0x82, &body))?;
        // Wait for SUBACK, then switch to a short timeout for keepalive checks.
        loop {
            let (kind, _) = s.read_packet()?;
            if kind >> 4 == 9 {
                break;
            }
        }
        s.sock.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(s)
    }

    fn send(&mut self, b: &[u8]) -> io::Result<()> {
        self.sock.write_all(b)?;
        self.last_send = Instant::now();
        Ok(())
    }

    fn read_packet(&mut self) -> io::Result<(u8, Vec<u8>)> {
        let mut h = [0u8; 1];
        self.sock.read_exact(&mut h)?;
        let mut len = 0usize;
        let mut mult = 1usize;
        for _ in 0..4 {
            let mut b = [0u8; 1];
            self.sock.read_exact(&mut b)?;
            len += (b[0] & 0x7f) as usize * mult;
            if b[0] & 0x80 == 0 {
                break;
            }
            mult *= 128;
        }
        if len > 1 << 20 {
            return Err(io::Error::other("oversized MQTT packet"));
        }
        let mut body = vec![0u8; len];
        self.sock.read_exact(&mut body)?;
        Ok((h[0], body))
    }

    /// Next published (topic, payload). Sends PINGREQ as needed; errors mean
    /// the connection is gone and the caller should reconnect.
    pub fn next(&mut self) -> io::Result<(String, Vec<u8>)> {
        loop {
            if self.last_send.elapsed() > Duration::from_secs(u64::from(KEEPALIVE) / 2) {
                self.send(&[0xC0, 0])?;
            }
            match self.read_packet() {
                Ok((kind, body)) if kind >> 4 == 3 => {
                    if body.len() < 2 {
                        continue;
                    }
                    let tl = u16::from_be_bytes([body[0], body[1]]) as usize;
                    if body.len() < 2 + tl {
                        continue;
                    }
                    let topic = String::from_utf8_lossy(&body[2..2 + tl]).to_string();
                    // QoS 0 has no packet id.
                    let mut rest = 2 + tl;
                    if (kind >> 1) & 3 > 0 {
                        rest += 2;
                    }
                    return Ok((topic, body.get(rest..).unwrap_or(&[]).to_vec()));
                }
                Ok(_) => continue, // PINGRESP and the like
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::encode_len;

    #[test]
    fn remaining_length() {
        let mut v = Vec::new();
        encode_len(321, &mut v);
        assert_eq!(v, [0xC1, 0x02]);
        v.clear();
        encode_len(0, &mut v);
        assert_eq!(v, [0]);
    }
}
