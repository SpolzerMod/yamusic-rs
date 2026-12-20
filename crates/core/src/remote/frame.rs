//! Кадры протокола: 4 байта длины (big-endian) и JSON.
//!
//! Длина ограничена [`MAX_FRAME`]: иначе одно соединение может съесть память.
//! Кодек не знает про TLS: ему дают буфер уже расшифрованных байт.

use std::io;

use super::proto::Msg;

/// Размер заголовка с длиной.
pub const HEADER: usize = 4;
/// Больше 4 МиБ кадров не бывает: даже очередь из сотен треков укладывается с запасом.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;

/// Кадр целиком: заголовок и тело.
pub fn encode(msg: &Msg) -> io::Result<Vec<u8>> {
    let body = serde_json::to_vec(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if body.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("кадр {} байт", body.len())));
    }
    let mut out = Vec::with_capacity(HEADER + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Забирает один целый кадр из начала буфера. `Ok(None)` — данных ещё не хватает.
pub fn take_frame(buf: &mut Vec<u8>) -> io::Result<Option<Msg>> {
    if buf.len() < HEADER {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("длина кадра {len}")));
    }
    if buf.len() < HEADER + len {
        return Ok(None);
    }
    let msg = serde_json::from_slice(&buf[HEADER..HEADER + len])
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    buf.drain(..HEADER + len);
    Ok(Some(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::proto::WireState;

    #[test]
    fn roundtrip() {
        let msg = Msg::State { state: WireState { seq: 1, server_name: "srv".into(), ..Default::default() } };
        let bytes = encode(&msg).unwrap();
        assert_eq!(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize, bytes.len() - HEADER);
        let mut buf = bytes;
        match take_frame(&mut buf).unwrap() {
            Some(Msg::State { state }) => assert_eq!(state.server_name, "srv"),
            other => panic!("не state: {other:?}"),
        }
        assert!(buf.is_empty());
    }

    #[test]
    fn partial_frame_waits() {
        let msg = Msg::Ping;
        let bytes = encode(&msg).unwrap();
        let mut buf = bytes[..bytes.len() - 1].to_vec();
        assert!(take_frame(&mut buf).unwrap().is_none());
        buf.push(*bytes.last().unwrap());
        assert!(matches!(take_frame(&mut buf).unwrap(), Some(Msg::Ping)));
    }

    #[test]
    fn oversized_and_zero_length_are_errors() {
        for len in [0u32, (MAX_FRAME + 1) as u32] {
            let mut buf = len.to_be_bytes().to_vec();
            buf.extend_from_slice(b"{}");
            assert!(take_frame(&mut buf).is_err(), "len={len}");
        }
    }

    #[test]
    fn invalid_utf8_is_an_error() {
        let mut buf = 2u32.to_be_bytes().to_vec();
        buf.extend_from_slice(&[0xff, 0xfe]);
        assert!(take_frame(&mut buf).is_err());
    }

    #[test]
    fn broken_json_is_an_error() {
        let mut buf = 2u32.to_be_bytes().to_vec();
        buf.extend_from_slice(b"[]");
        assert!(take_frame(&mut buf).is_err());
    }
}
