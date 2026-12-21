//! A small MQTT 3.1.1 client: connect, publish a few messages, disconnect.
//!
//! Enough for Home Assistant's MQTT integration (the Mosquitto add-on): messages are sent at
//! QoS 0, discovery and state messages are retained. Standard library only.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Broker {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub topic: String,
    pub payload: Vec<u8>,
    pub retain: bool,
}

impl Message {
    pub fn new(topic: impl Into<String>, payload: impl Into<Vec<u8>>, retain: bool) -> Message {
        Message { topic: topic.into(), payload: payload.into(), retain }
    }
}

/// MQTT's variable-length "remaining length".
fn encode_len(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let mut byte = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if n == 0 {
            break;
        }
    }
}

fn put_str(s: &[u8], out: &mut Vec<u8>) {
    let n = s.len().min(u16::MAX as usize);
    out.push((n >> 8) as u8);
    out.push((n & 0xFF) as u8);
    out.extend_from_slice(&s[..n]);
}

fn packet(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    encode_len(body.len(), &mut out);
    out.extend_from_slice(body);
    out
}

/// CONNECT, with an optional last will (sent by the broker if the connection drops).
pub fn connect_packet(client_id: &str, username: &str, password: &str, will: Option<&Message>, keep_alive: u16) -> Vec<u8> {
    let mut body = Vec::new();
    put_str(b"MQTT", &mut body);
    body.push(4); // protocol level 3.1.1
    let mut flags = 0x02u8; // clean session
    if let Some(w) = will {
        flags |= 0x04;
        if w.retain {
            flags |= 0x20;
        }
    }
    if !username.is_empty() {
        flags |= 0x80;
        if !password.is_empty() {
            flags |= 0x40;
        }
    }
    body.push(flags);
    body.push((keep_alive >> 8) as u8);
    body.push((keep_alive & 0xFF) as u8);
    put_str(client_id.as_bytes(), &mut body);
    if let Some(w) = will {
        put_str(w.topic.as_bytes(), &mut body);
        put_str(&w.payload, &mut body);
    }
    if !username.is_empty() {
        put_str(username.as_bytes(), &mut body);
        if !password.is_empty() {
            put_str(password.as_bytes(), &mut body);
        }
    }
    packet(0x10, &body)
}

/// PUBLISH at QoS 0.
pub fn publish_packet(m: &Message) -> Vec<u8> {
    let mut body = Vec::new();
    put_str(m.topic.as_bytes(), &mut body);
    body.extend_from_slice(&m.payload);
    packet(0x30 | if m.retain { 0x01 } else { 0 }, &body)
}

pub const DISCONNECT: [u8; 2] = [0xE0, 0x00];

fn connack_error(code: u8) -> String {
    match code {
        1 => "the broker doesn't support MQTT 3.1.1".into(),
        2 => "the broker refused the client name".into(),
        3 => "the MQTT service isn't available on the broker".into(),
        4 => "wrong username or password".into(),
        5 => "not allowed to connect (check the username and password)".into(),
        n => format!("the broker refused the connection (code {n})"),
    }
}

/// Connect, send every message, and disconnect.
pub fn publish(broker: &Broker, client_id: &str, messages: &[Message]) -> Result<(), String> {
    if broker.host.trim().is_empty() {
        return Err("no broker address is set".into());
    }
    let addr = (broker.host.trim(), broker.port)
        .to_socket_addrs()
        .map_err(|e| format!("couldn't find {}: {e}", broker.host.trim()))?
        .next()
        .ok_or_else(|| format!("couldn't find {}", broker.host.trim()))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(8))
        .map_err(|e| format!("couldn't connect to {}:{}: {e}", broker.host.trim(), broker.port))?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(10))).ok();
    stream.set_nodelay(true).ok();

    stream
        .write_all(&connect_packet(client_id, &broker.username, &broker.password, None, 30))
        .map_err(|e| format!("couldn't talk to the broker: {e}"))?;
    let mut ack = [0u8; 4];
    stream
        .read_exact(&mut ack)
        .map_err(|e| format!("the broker didn't answer ({e}). Is it an MQTT broker on that port?"))?;
    if ack[0] != 0x20 || ack[1] != 0x02 {
        return Err("the broker sent an unexpected answer. Is it an MQTT broker on that port?".into());
    }
    if ack[3] != 0 {
        return Err(connack_error(ack[3]));
    }
    for m in messages {
        stream.write_all(&publish_packet(m)).map_err(|e| format!("couldn't send to the broker: {e}"))?;
    }
    let _ = stream.write_all(&DISCONNECT);
    let _ = stream.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn remaining_length() {
        let mut v = Vec::new();
        encode_len(0, &mut v);
        assert_eq!(v, [0]);
        v.clear();
        encode_len(127, &mut v);
        assert_eq!(v, [127]);
        v.clear();
        encode_len(128, &mut v);
        assert_eq!(v, [0x80, 0x01]);
        v.clear();
        encode_len(16_383, &mut v);
        assert_eq!(v, [0xFF, 0x7F]);
        v.clear();
        encode_len(321, &mut v);
        assert_eq!(v, [0xC1, 0x02]);
    }

    #[test]
    fn connect_bytes() {
        let p = connect_packet("pms", "u", "p", None, 30);
        assert_eq!(
            p,
            [0x10, 21, 0, 4, b'M', b'Q', b'T', b'T', 4, 0xC2, 0, 30, 0, 3, b'p', b'm', b's', 0, 1, b'u', 0, 1, b'p']
        );
        let anon = connect_packet("pms", "", "", None, 30);
        assert_eq!(anon[9], 0x02);
    }

    #[test]
    fn publish_bytes() {
        let p = publish_packet(&Message::new("a/b", "hi", true));
        assert_eq!(p, [0x31, 7, 0, 3, b'a', b'/', b'b', b'h', b'i']);
    }

    /// A pretend broker: accepts with `code`, then returns every byte it was sent.
    fn fake_broker(code: u8) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut first = [0u8; 2];
            s.read_exact(&mut first).unwrap();
            let mut rest = vec![0u8; first[1] as usize];
            s.read_exact(&mut rest).unwrap();
            s.write_all(&[0x20, 0x02, 0x00, code]).unwrap();
            let mut all = Vec::new();
            let _ = s.read_to_end(&mut all);
            all
        });
        (port, t)
    }

    #[test]
    fn publishes_to_a_broker() {
        let (port, t) = fake_broker(0);
        let b = Broker { host: "127.0.0.1".into(), port, username: String::new(), password: String::new() };
        publish(&b, "pms", &[Message::new("x", "1", false)]).unwrap();
        let sent = t.join().unwrap();
        assert_eq!(sent, [0x30, 4, 0, 1, b'x', b'1', 0xE0, 0x00]);
    }

    #[test]
    fn bad_password_is_explained() {
        let (port, t) = fake_broker(5);
        let b = Broker { host: "127.0.0.1".into(), port, username: "u".into(), password: "bad".into() };
        let e = publish(&b, "pms", &[]).unwrap_err();
        assert!(e.contains("username and password"), "{e}");
        let _ = t.join();
    }
}
