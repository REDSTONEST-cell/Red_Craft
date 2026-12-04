//! 本机「对局域网开放」的游戏。
//!
//! Minecraft 对局域网开放后，每 1.5 秒向 224.0.2.60:4445 广播 `[MOTD]名称[/MOTD][AD]端口[/AD]`。
//! 陶瓦创建房间时用它听到的第一个广播，不区分来自哪台电脑；局域网里有其他电脑（例如服务器）
//! 也在广播时，可能选中别人的游戏。这里由启动器自己监听广播、只保留本机能连上的游戏，
//! 并在陶瓦扫描期间只在本机重复广播这个游戏，让陶瓦先听到它。

use std::collections::HashMap;
use std::io;
use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, SockAddr, Socket, Type};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 2, 60);
const PORT: u16 = 4445;

/// 一条局域网游戏广播
#[derive(Debug, Clone, PartialEq)]
pub struct Broadcast {
    pub motd: String,
    pub port: u16,
    pub from: IpAddr,
}

/// 解析广播内容：`[MOTD]…[/MOTD][AD]端口[/AD]`
pub fn parse(data: &[u8]) -> Option<(String, u16)> {
    let text = String::from_utf8_lossy(data);
    let between = |open: &str, close: &str| -> Option<String> {
        let start = text.find(open)? + open.len();
        let end = start + text[start..].find(close)?;
        Some(text[start..end].to_string())
    };
    let motd = between("[MOTD]", "[/MOTD]")?;
    let port = between("[AD]", "[/AD]")?.trim().parse().ok().filter(|p| *p != 0)?;
    Some((motd, port))
}

/// 本机这个端口上是否有游戏（能从 127.0.0.1 连上）
pub fn is_local(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)), Duration::from_millis(400)).is_ok()
}

/// 监听局域网游戏广播（与游戏、陶瓦共用 4445 端口）
pub struct Listener {
    socket: Socket,
}

impl Listener {
    pub fn open() -> io::Result<Self> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_reuse_address(true)?;
        socket.bind(&SockAddr::from(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT)))?;
        socket.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
        socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        Ok(Listener { socket })
    }

    /// 等待下一条广播；200 毫秒内没有收到时返回 `None`
    pub fn recv(&self) -> Option<Broadcast> {
        let mut buf = [MaybeUninit::<u8>::uninit(); 1024];
        let (n, from) = self.socket.recv_from(&mut buf).ok()?;
        // SAFETY: recv_from 已经写入了前 n 个字节
        let data = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
        let (motd, port) = parse(data)?;
        Some(Broadcast { motd, port, from: from.as_socket()?.ip() })
    }
}

/// 找本机对局域网开放的游戏的结果
pub enum Found {
    /// 本机的游戏：(名称, 端口)
    Local(String, u16),
    /// 一直没有收到任何广播（可能是网络环境收不到组播），交给陶瓦自己扫描
    Silent,
    /// 只听到其他电脑的游戏，等了一段时间也没有本机的
    OnlyForeign,
    Cancelled,
}

/// 监听广播直到找到本机的游戏。其他电脑的游戏通过 `on_foreign` 报告（每个地址和端口只报告一次）。
pub fn find_local_game(cancel: &AtomicBool, wait: Duration, mut on_foreign: impl FnMut(IpAddr, u16)) -> Found {
    let Ok(listener) = Listener::open() else { return Found::Silent };
    let started = Instant::now();
    let mut checked: HashMap<u16, bool> = HashMap::new();
    let mut reported = std::collections::HashSet::new();
    let mut heard = false;
    while !cancel.load(Ordering::Relaxed) {
        if started.elapsed() >= wait {
            return if heard { Found::OnlyForeign } else { Found::Silent };
        }
        let Some(b) = listener.recv() else { continue };
        heard = true;
        let local = *checked.entry(b.port).or_insert_with(|| is_local(b.port));
        if local {
            return Found::Local(b.motd, b.port);
        }
        if reported.insert((b.from, b.port)) {
            on_foreign(b.from, b.port);
        }
    }
    Found::Cancelled
}

/// 只在本机重复广播一个游戏（组播 TTL 为 0，不会发到局域网），停止时丢弃返回值即可
pub struct Announcer {
    stop: Arc<AtomicBool>,
}

impl Drop for Announcer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// 每 30 毫秒广播一次，直到返回值被丢弃
pub fn announce(motd: &str, port: u16) -> io::Result<Announcer> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_multicast_ttl_v4(0)?;
    let packet = format!("[MOTD]{motd}[/MOTD][AD]{port}[/AD]").into_bytes();
    let target = SockAddr::from(SocketAddrV4::new(GROUP, PORT));
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            let _ = socket.send_to(&packet, &target);
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    Ok(Announcer { stop })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lan_broadcasts() {
        assert_eq!(parse(b"[MOTD]REDSTONE - New World[/MOTD][AD]25565[/AD]"), Some(("REDSTONE - New World".into(), 25565)));
        assert_eq!(parse("[MOTD]中文 世界[/MOTD][AD] 25677 [/AD]".as_bytes()), Some(("中文 世界".into(), 25677)));
        assert_eq!(parse(b"[MOTD]x[/MOTD]"), None);
        assert_eq!(parse(b"[MOTD]x[/MOTD][AD]abc[/AD]"), None);
        assert_eq!(parse(b"[MOTD]x[/MOTD][AD]0[/AD]"), None);
    }

    #[test]
    fn local_ports_are_detected() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(is_local(port));
        drop(l);
        assert!(!is_local(port));
    }

    /// 本机广播能被监听到（环境不支持组播时跳过）
    #[test]
    fn announcements_reach_local_listener() {
        let Ok(listener) = Listener::open() else { return };
        let game = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = game.local_addr().unwrap().port();
        let _a = announce("Test World", port).unwrap();
        let cancel = AtomicBool::new(false);
        drop(listener);
        match find_local_game(&cancel, Duration::from_secs(2), |_, _| {}) {
            Found::Local(motd, p) => {
                assert_eq!(motd, "Test World");
                assert_eq!(p, port);
            }
            Found::Silent => eprintln!("此环境收不到组播，跳过"),
            _ => panic!("应当找到本机的游戏"),
        }
    }
}
