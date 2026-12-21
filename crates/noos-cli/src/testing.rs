use std::{
    io,
    net::{IpAddr, SocketAddr, TcpListener, UdpSocket},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Udp,
    Tcp,
}

#[derive(Debug)]
pub struct HeldPort {
    port: u16,
    udp: Vec<UdpSocket>,
    tcp: Vec<TcpListener>,
}

impl HeldPort {
    pub fn hold(candidates: impl IntoIterator<Item = u16>, ips: &[IpAddr]) -> Option<Self> {
        Self::hold_with(candidates, ips, UdpSocket::bind, TcpListener::bind)
    }

    pub fn hold_with(
        candidates: impl IntoIterator<Item = u16>,
        ips: &[IpAddr],
        mut bind_udp: impl FnMut(SocketAddr) -> io::Result<UdpSocket>,
        mut bind_tcp: impl FnMut(SocketAddr) -> io::Result<TcpListener>,
    ) -> Option<Self> {
        candidates
            .into_iter()
            .find_map(|port| Self::bind_all(port, ips, &mut bind_udp, &mut bind_tcp).ok())
    }

    fn bind_all(
        port: u16,
        ips: &[IpAddr],
        bind_udp: &mut impl FnMut(SocketAddr) -> io::Result<UdpSocket>,
        bind_tcp: &mut impl FnMut(SocketAddr) -> io::Result<TcpListener>,
    ) -> io::Result<Self> {
        let mut held = Self {
            port,
            udp: Vec::new(),
            tcp: Vec::new(),
        };
        for ip in ips {
            let addr = SocketAddr::new(*ip, port);
            held.udp.push(bind_udp(addr)?);
            held.tcp.push(bind_tcp(addr)?);
        }
        Ok(held)
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    #[must_use]
    pub fn addresses(&self) -> Vec<(Transport, SocketAddr)> {
        let udp = self
            .udp
            .iter()
            .filter_map(|socket| socket.local_addr().ok())
            .map(|addr| (Transport::Udp, addr));
        let tcp = self
            .tcp
            .iter()
            .filter_map(|socket| socket.local_addr().ok())
            .map(|addr| (Transport::Tcp, addr));
        udp.chain(tcp).collect()
    }

    pub fn release(&mut self, transport: Transport, ip: IpAddr) {
        let held_elsewhere = |addr: io::Result<SocketAddr>| !addr.is_ok_and(|addr| addr.ip() == ip);
        match transport {
            Transport::Udp => self
                .udp
                .retain(|socket| held_elsewhere(socket.local_addr())),
            Transport::Tcp => self
                .tcp
                .retain(|socket| held_elsewhere(socket.local_addr())),
        }
    }
}
