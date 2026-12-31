//! On-demand DNS-SD. Results are address hints only. No tokens, pins,
//! account names, or persistent device identifiers enter this protocol.
use anyhow::{Context, Result, ensure};
use sc_model::LanService;
use socket2::{Domain, Socket, Type};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    time::{Instant, timeout_at},
};

const SERVICE: &str = "_syncclip._tcp.local";
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const PORT: u16 = 5353;
const PTR: u16 = 12;
const SRV: u16 = 33;
const TXT: u16 = 16;
const A: u16 = 1;
const AAAA: u16 = 28;

fn socket() -> Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, PORT)).into())?;
    socket.set_multicast_ttl_v4(255)?;
    socket.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
    Ok(UdpSocket::from_std(socket.into())?)
}

fn name(buf: &mut Vec<u8>, s: &str) {
    for label in s.split('.') {
        buf.push(label.len() as u8);
        buf.extend(label.as_bytes());
    }
    buf.push(0);
}

fn query() -> Vec<u8> {
    let mut buf = vec![0; 12];
    buf[5] = 1;
    name(&mut buf, SERVICE);
    buf.extend(PTR.to_be_bytes());
    buf.extend(1_u16.to_be_bytes());
    buf
}

fn record(buf: &mut Vec<u8>, owner: &str, kind: u16, data: &[u8]) {
    name(buf, owner);
    buf.extend(kind.to_be_bytes());
    buf.extend(if kind == PTR { 1_u16 } else { 0x8001 }.to_be_bytes());
    buf.extend(120_u32.to_be_bytes());
    buf.extend((data.len() as u16).to_be_bytes());
    buf.extend(data);
}

fn response(id: &str, address: SocketAddr) -> Vec<u8> {
    let instance = format!("{id}.{SERVICE}");
    let host = format!("{id}.local");
    let mut buf = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 3];
    let mut ptr = Vec::new();
    name(&mut ptr, &instance);
    record(&mut buf, SERVICE, PTR, &ptr);
    let mut srv = vec![0; 4];
    srv.extend(address.port().to_be_bytes());
    name(&mut srv, &host);
    record(&mut buf, &instance, SRV, &srv);
    record(&mut buf, &instance, TXT, &[0]);
    match address.ip() {
        IpAddr::V4(ip) => record(&mut buf, &host, A, &ip.octets()),
        IpAddr::V6(ip) => record(&mut buf, &host, AAAA, &ip.octets()),
    }
    buf
}

fn word(buf: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes(buf.get(pos..pos + 2)?.try_into().ok()?))
}

// Compressed suffixes may point into earlier questions or RDATA. Leave
// the caller at the byte after the original encoded name.
fn read_name(buf: &[u8], pos: &mut usize) -> Option<String> {
    let mut next = *pos;
    let mut jumped = false;
    let mut out = String::new();
    for _ in 0..128 {
        let n = *buf.get(next)? as usize;
        if n & 0xc0 == 0xc0 {
            let target = (word(buf, next)? & 0x3fff) as usize;
            if target >= next {
                return None;
            }
            if !jumped {
                *pos = next + 2;
                jumped = true;
            }
            next = target;
            continue;
        }
        next += 1;
        if n == 0 {
            if !jumped {
                *pos = next;
            }
            return Some(out);
        }
        if n > 63 || out.len() + n + 1 > 254 {
            return None;
        }
        let label = std::str::from_utf8(buf.get(next..next + n)?).ok()?;
        if label.contains('.') || label.chars().any(char::is_control) {
            return None;
        }
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(label);
        next += n;
    }
    None
}

fn questions(buf: &[u8]) -> Option<(usize, bool)> {
    let mut pos = 12;
    let mut requested = false;
    for _ in 0..word(buf, 4)? {
        let owner = read_name(buf, &mut pos)?;
        let kind = word(buf, pos)?;
        let class = word(buf, pos + 2)? & 0x7fff;
        pos += 4;
        requested |= owner.eq_ignore_ascii_case(SERVICE) && matches!(kind, PTR | 255) && class == 1;
    }
    Some((pos, requested))
}

#[derive(Default)]
struct Answers {
    names: BTreeSet<String>,
    services: BTreeMap<String, (String, u16)>,
    addresses: BTreeMap<String, BTreeSet<String>>,
}

impl Answers {
    fn parse(&mut self, buf: &[u8]) -> Option<()> {
        if word(buf, 2)? & 0xf80f != 0x8000 {
            return None;
        }
        let (mut pos, _) = questions(buf)?;
        let count = word(buf, 6)? as usize + word(buf, 8)? as usize + word(buf, 10)? as usize;
        for _ in 0..count {
            let owner = read_name(buf, &mut pos)?.to_ascii_lowercase();
            let kind = word(buf, pos)?;
            let class = word(buf, pos + 2)? & 0x7fff;
            let ttl = buf.get(pos + 4..pos + 8)?;
            let len = word(buf, pos + 8)? as usize;
            pos += 10;
            let data = buf.get(pos..pos + len)?;
            let mut offset = pos;
            pos += len;
            if class != 1 || ttl == [0; 4] {
                continue;
            }
            match kind {
                PTR if owner == SERVICE && self.names.len() < 128 => {
                    let instance = read_name(buf, &mut offset)?.to_ascii_lowercase();
                    if offset == pos && instance.ends_with("._syncclip._tcp.local") {
                        self.names.insert(instance);
                    }
                }
                SRV if owner.ends_with("._syncclip._tcp.local")
                    && len >= 7
                    && self.services.len() < 128 =>
                {
                    let port = word(data, 4)?;
                    offset += 6;
                    let host = read_name(buf, &mut offset)?.to_ascii_lowercase();
                    if offset == pos && port != 0 && host.ends_with(".local") {
                        self.services.insert(owner, (host, port));
                    }
                }
                A | AAAA if self.addresses.len() < 256 && owner.ends_with(".local") => {
                    let ip = if kind == A {
                        IpAddr::from(<[u8; 4]>::try_from(data).ok()?)
                    } else {
                        IpAddr::from(<[u8; 16]>::try_from(data).ok()?)
                    };
                    let hosts = self.addresses.entry(owner).or_default();
                    if hosts.len() < 16 && !ip.is_unspecified() && !ip.is_multicast() {
                        hosts.insert(ip.to_string());
                    }
                }
                _ => {}
            }
        }
        Some(())
    }

    fn finish(mut self) -> Vec<LanService> {
        self.names
            .into_iter()
            .filter_map(|name| {
                let (host, port) = self.services.remove(&name)?;
                let addresses = self
                    .addresses
                    .get(&host)?
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>();
                if addresses.is_empty() {
                    return None;
                }
                Some(LanService {
                    instance: name.strip_suffix("._syncclip._tcp.local")?.to_owned(),
                    host,
                    port,
                    addresses,
                })
            })
            .collect()
    }
}

pub async fn discover() -> Result<Vec<LanService>> {
    let socket = socket().context("open LAN discovery socket")?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut answers = Answers::default();
    let mut packet = [0u8; 9000];
    let query = query();
    for end in [deadline - Duration::from_secs(2), deadline] {
        timeout_at(deadline, socket.send_to(&query, (GROUP, PORT))).await??;
        while Instant::now() < end {
            let Ok(result) = timeout_at(end, socket.recv_from(&mut packet)).await else {
                break;
            };
            let (len, source) = result?;
            if source.port() == PORT {
                answers.parse(&packet[..len]);
            }
        }
    }
    Ok(answers.finish())
}

pub async fn advertise(
    address: SocketAddr,
    mut running: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    ensure!(
        !address.ip().is_loopback() && !address.ip().is_unspecified(),
        "no LAN address"
    );
    let socket = socket()?;
    let mut id = [0; 10];
    getrandom::fill(&mut id)?;
    let answer = response(&format!("sc-{}", hex::encode(id)), address);
    let mut buf = [0; 1500];
    let mut last = None;
    loop {
        if *running.borrow_and_update() {
            socket.send_to(&answer, (GROUP, PORT)).await?;
            last = Some(Instant::now());
        }
        loop {
            tokio::select! {
                changed=running.changed()=>{changed?;break;}
                result=socket.recv_from(&mut buf)=>{
                    let (n,source)=result?;
                    if !*running.borrow() || source.port()!=PORT || n<12 || buf[2]&0xf8!=0
                        || last.is_some_and(|t|t.elapsed()<Duration::from_millis(100)) { continue; }
                    if matches!(questions(&buf[..n]),Some((_,true))){break;}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compressed_ptr_and_duplicate_packets_only_yield_address_hints() -> Result<()> {
        let q = query();
        assert_eq!(questions(&q), Some((q.len(), true)));
        let mut buf = response("sc-123", "192.0.2.7:8765".parse()?);
        let rdata = q.len() + 6;
        let end = rdata + 7 + SERVICE.len() + 2;
        buf.splice(rdata + 7..end, [0xc0, 12]);
        buf[rdata - 1] = 9;
        let mut answers = Answers::default();
        for _ in 0..2 {
            answers.parse(&buf).context("compressed packet")?;
        }
        assert_eq!(
            answers.finish(),
            [LanService {
                instance: "sc-123".into(),
                host: "sc-123.local".into(),
                port: 8765,
                addresses: vec!["192.0.2.7".into()]
            }]
        );
        for end in 0..buf.len() {
            assert!(Answers::default().parse(&buf[..end]).is_none());
        }
        assert!(read_name(&[0xc0, 0], &mut 0).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn loopback_udp_and_ipv6_record() -> Result<()> {
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let data = response("sc-random", "[2001:db8::1]:8765".parse()?);
        socket.send_to(&data, socket.local_addr()?).await?;
        let mut buf = [0; 512];
        let n = tokio::time::timeout(Duration::from_secs(1), socket.recv(&mut buf)).await??;
        let mut answers = Answers::default();
        answers.parse(&buf[..n]).context("DNS response")?;
        assert_eq!(answers.finish()[0].addresses, ["2001:db8::1"]);
        Ok(())
    }
}
