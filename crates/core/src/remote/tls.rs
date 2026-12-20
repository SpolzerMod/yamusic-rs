//! TLS-соединение с кадрами поверх него.
//!
//! `rustls::Connection` работает с записями TLS, а не с потоком: читать нужно через
//! `read_tls`/`process_new_packets`, а писать — через `write_tls`. Здесь это собрано в
//! [`Link`], который отдаёт и принимает целые кадры и не путается на таймаутах.

use rustls::Connection;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use super::frame::{self, HEADER, MAX_FRAME};
use super::proto::Msg;

/// Один кадр не должен занимать больше памяти, чем разрешено протоколом.
fn too_big(len: usize) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("кадр {len} байт"))
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// Шифрованный канал и буфер недочитанного.
pub struct Link {
    conn: Connection,
    sock: TcpStream,
    pending: Vec<u8>,
}

impl Link {
    pub fn new(conn: Connection, sock: TcpStream) -> Link {
        Link { conn, sock, pending: Vec::new() }
    }

    pub fn socket(&self) -> &TcpStream {
        &self.sock
    }

    /// Завершает TLS-хендшейк. Ошибка по таймауту — тоже ошибка.
    pub fn handshake(&mut self, timeout: Duration) -> io::Result<()> {
        self.sock.set_read_timeout(Some(timeout))?;
        self.sock.set_write_timeout(Some(timeout))?;
        self.flush()?;
        while self.conn.is_handshaking() {
            if !self.pump(timeout)? {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "TLS-хендшейк не завершился"));
            }
            self.flush()?;
        }
        Ok(())
    }

    /// Сертификат собеседника (DER). Доступен после хендшейка.
    pub fn peer_cert(&self) -> Option<Vec<u8>> {
        self.conn.peer_certificates()?.first().map(|c| c.as_ref().to_vec())
    }

    pub fn send(&mut self, msg: &Msg) -> io::Result<()> {
        let bytes = frame::encode(msg)?;
        self.conn.writer().write_all(&bytes)?;
        self.flush()
    }

    /// Следующий целый кадр. `Ok(None)` — за `timeout` ничего не пришло.
    pub fn recv(&mut self, timeout: Duration) -> io::Result<Option<Msg>> {
        loop {
            if let Some(msg) = frame::take_frame(&mut self.pending)? {
                return Ok(Some(msg));
            }
            if !self.pump(timeout)? {
                return Ok(None);
            }
        }
    }

    /// Читает из сокета не больше одной записи TLS. `Ok(false)` — таймаут.
    fn pump(&mut self, timeout: Duration) -> io::Result<bool> {
        self.sock.set_read_timeout(Some(timeout))?;
        match self.conn.read_tls(&mut self.sock) {
            Ok(0) => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "соединение закрыто")),
            Ok(_) => {
                self.conn
                    .process_new_packets()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                self.drain()?;
                self.flush()?;
                Ok(true)
            }
            Err(e) if is_timeout(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Переносит расшифрованные байты из rustls в свой буфер.
    fn drain(&mut self) -> io::Result<()> {
        let mut tmp = [0u8; 8192];
        loop {
            match self.conn.reader().read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    self.pending.extend_from_slice(&tmp[..n]);
                    if self.pending.len() > MAX_FRAME + HEADER {
                        return Err(too_big(self.pending.len()));
                    }
                }
                Err(e) if is_timeout(&e) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.sock)?;
        }
        Ok(())
    }
}


/// Байтовый поток поверх TLS: нужен WebSocket, которому мало кадров протокола.
pub struct TlsIo {
    conn: Connection,
    sock: TcpStream,
}

impl TlsIo {
    pub fn new(conn: Connection, sock: TcpStream) -> TlsIo {
        TlsIo { conn, sock }
    }

    pub fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
        self.sock.set_read_timeout(Some(timeout))
    }

    pub fn handshake(&mut self, timeout: Duration) -> io::Result<()> {
        self.sock.set_read_timeout(Some(timeout))?;
        self.sock.set_write_timeout(Some(timeout))?;
        self.flush()?;
        while self.conn.is_handshaking() {
            match self.conn.read_tls(&mut self.sock) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "TLS закрыт")),
                Ok(_) => {
                    self.conn
                        .process_new_packets()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    self.flush()?;
                }
                Err(e) if is_timeout(&e) => {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "TLS-хендшейк не завершился"))
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.sock)?;
        }
        Ok(())
    }
}

impl Read for TlsIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.conn.reader().read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if is_timeout(&e) => {}
                Err(e) => return Err(e),
            }
            match self.conn.read_tls(&mut self.sock) {
                Ok(0) => return Ok(0),
                Ok(_) => {
                    self.conn
                        .process_new_packets()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    self.flush()?;
                }
                Err(e) if is_timeout(&e) => return Err(e),
                Err(e) => return Err(e),
            }
        }
    }
}

impl Write for TlsIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.conn.writer().write(buf)?;
        self.flush()?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.sock)?;
        }
        Ok(())
    }
}
