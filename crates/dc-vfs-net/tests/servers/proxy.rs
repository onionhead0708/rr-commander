// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! A small proxy: SOCKS 4a, SOCKS 5 and HTTP CONNECT on one port. The user
//! is `out`, the password `pass`. It knows the name `inner.test`, which
//! nobody else does.

use std::{
    io::{self, Read as _, Write as _},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Its port, and how many connections it made.
pub fn start() -> (u16, Arc<AtomicUsize>) {
    let made = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = made.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let count = count.clone();
            std::thread::spawn(move || {
                if let Ok(Some((inner, outer))) = handshake(stream) {
                    count.fetch_add(1, Ordering::SeqCst);
                    pump(inner, outer);
                }
            });
        }
    });
    (port, made)
}

fn pump(a: TcpStream, b: TcpStream) {
    let copy = |mut from: TcpStream, mut to: TcpStream| {
        let _ = io::copy(&mut from, &mut to);
        let _ = to.shutdown(Shutdown::Write);
    };
    let (a2, b2) = (a.try_clone().unwrap(), b.try_clone().unwrap());
    std::thread::spawn(move || copy(a2, b2));
    copy(b, a);
}

fn dial(host: &str, port: u16) -> io::Result<TcpStream> {
    let host = if host == "inner.test" {
        "127.0.0.1"
    } else {
        host
    };
    TcpStream::connect((host, port))
}

fn until(stream: &mut TcpStream, end: &[u8]) -> io::Result<String> {
    let mut text = Vec::new();
    while !text.ends_with(end) {
        text.push(byte(stream)?);
    }
    text.truncate(text.len() - end.len());
    Ok(String::from_utf8(text).unwrap())
}

fn byte(stream: &mut TcpStream) -> io::Result<u8> {
    let mut one = [0];
    stream.read_exact(&mut one)?;
    Ok(one[0])
}

fn text(stream: &mut TcpStream) -> io::Result<String> {
    let mut text = vec![0; byte(stream)?.into()];
    stream.read_exact(&mut text)?;
    Ok(String::from_utf8(text).unwrap())
}

fn port(stream: &mut TcpStream) -> io::Result<u16> {
    Ok(u16::from_be_bytes([byte(stream)?, byte(stream)?]))
}

type Pair = Option<(TcpStream, TcpStream)>;

fn handshake(mut s: TcpStream) -> io::Result<Pair> {
    match byte(&mut s)? {
        5 => {
            let methods = byte(&mut s)?;
            let offered: Vec<u8> = (0..methods).map(|_| byte(&mut s).unwrap()).collect();
            if !offered.contains(&2) {
                s.write_all(&[5, 255])?;
                return Ok(None);
            }
            s.write_all(&[5, 2])?;
            assert_eq!(byte(&mut s)?, 1);
            let login = (text(&mut s)?, text(&mut s)?);
            if login != ("out".into(), "pass".into()) {
                s.write_all(&[1, 1])?;
                return Ok(None);
            }
            s.write_all(&[1, 0])?;
            assert_eq!([byte(&mut s)?, byte(&mut s)?, byte(&mut s)?], [5, 1, 0]);
            let host = match byte(&mut s)? {
                3 => text(&mut s)?,
                1 => {
                    let ip: Vec<String> =
                        (0..4).map(|_| byte(&mut s).unwrap().to_string()).collect();
                    ip.join(".")
                }
                kind => panic!("address kind {kind}"),
            };
            let port = port(&mut s)?;
            let Ok(out) = dial(&host, port) else {
                s.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])?;
                return Ok(None);
            };
            s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
            Ok(Some((s, out)))
        }
        4 => {
            assert_eq!(byte(&mut s)?, 1);
            let port = port(&mut s)?;
            let ip = [byte(&mut s)?, byte(&mut s)?, byte(&mut s)?, byte(&mut s)?];
            if until(&mut s, &[0])? != "out" {
                s.write_all(&[0, 93, 0, 0, 0, 0, 0, 0])?;
                return Ok(None);
            }
            let host = match ip {
                [0, 0, 0, _] => until(&mut s, &[0])?,
                ip => std::net::Ipv4Addr::from(ip).to_string(),
            };
            let out = dial(&host, port)?;
            s.write_all(&[0, 90, 0, 0, 0, 0, 0, 0])?;
            Ok(Some((s, out)))
        }
        _ => {
            // "CONNECT host:port HTTP/1.1", without its first letter.
            let head = until(&mut s, b"\r\n\r\n")?;
            // out:pass
            if !head.contains("Proxy-Authorization: Basic b3V0OnBhc3M=") {
                s.write_all(b"HTTP/1.1 407 Who are you\r\n\r\n")?;
                return Ok(None);
            }
            let target = head.split(' ').nth(1).unwrap();
            let (host, port) = target.rsplit_once(':').unwrap();
            let out = dial(host, port.parse().unwrap())?;
            s.write_all(b"HTTP/1.1 200 Connected\r\nX: y\r\n\r\n")?;
            Ok(Some((s, out)))
        }
    }
}
