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
    pub fn hold(_candidates: impl IntoIterator<Item = u16>, _ips: &[IpAddr]) -> Option<Self> {
        todo!()
    }

    pub fn hold_with(
        _candidates: impl IntoIterator<Item = u16>,
        _ips: &[IpAddr],
        _bind_udp: impl FnMut(SocketAddr) -> io::Result<UdpSocket>,
        _bind_tcp: impl FnMut(SocketAddr) -> io::Result<TcpListener>,
    ) -> Option<Self> {
        todo!()
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        todo!()
    }

    #[must_use]
    pub fn addresses(&self) -> Vec<(Transport, SocketAddr)> {
        todo!()
    }

    pub fn release(&mut self, _transport: Transport, _ip: IpAddr) {
        todo!()
    }
}
