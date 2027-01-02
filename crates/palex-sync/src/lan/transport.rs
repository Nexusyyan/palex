//! Mutually authenticated 2-roundtrip handshake and ChaCha20-Poly1305 length-prefixed TCP framing.

use std::net::SocketAddr;
use std::time::Duration;

use palex_protocol::DevicePlatform;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

use crate::lan::config::validate_device_id;
use crate::lan::crypto::{
    CipherState, LAN_PROTOCOL_VERSION, MAX_LAN_FRAME_BYTES, ROLE_CLIENT, ROLE_SERVER,
    compute_handshake_mac, derive_session_keys, random_nonce, verify_handshake_mac,
};
use crate::lan::error::LanError;
use crate::lan::protocol::{
    ClientAuth, ClientHello, LanFrame, MAX_HANDSHAKE_FRAME_BYTES, ServerAuthResult, ServerHello,
};

/// Default handshake timeout enforced before disconnecting unauthenticated peers.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Verified identity of a mutually authenticated LAN peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub device_id: String,
    pub platform: DevicePlatform,
    pub listen_port: Option<u16>,
}

/// Encrypted, mutually authenticated full-duplex TCP stream for LAN P2P frames.
///
/// Reuses single contiguous send/receive buffers with in-place ChaCha20-Poly1305 AEAD
/// so 256 KiB chunk transfers avoid repeated allocations and TCP header/body splits
/// while remaining 100% wire-compatible with paired peers.
pub struct EncryptedStream {
    stream: TcpStream,
    send_cipher: CipherState,
    recv_cipher: CipherState,
    send_buf: Vec<u8>,
    recv_buf: Vec<u8>,
}

impl EncryptedStream {
    /// Returns the socket address of the connected remote peer.
    pub fn peer_addr(&self) -> Result<SocketAddr, LanError> {
        self.stream.peer_addr().map_err(LanError::from)
    }

    /// Encrypts in place and writes a single `LanFrame` in one contiguous `write_all`.
    pub async fn send_frame(&mut self, frame: &LanFrame) -> Result<(), LanError> {
        encode_and_send_frame(&mut self.stream, &mut self.send_cipher, &mut self.send_buf, frame)
            .await
    }

    /// Reads, authenticates, decrypts in place, and decodes a single `LanFrame`.
    pub async fn recv_frame(&mut self) -> Result<LanFrame, LanError> {
        recv_and_decode_frame(&mut self.stream, &mut self.recv_cipher, &mut self.recv_buf).await
    }

    /// Splits this stream into independent cancel-safe reader and writer halves.
    pub fn into_split(self) -> (EncryptedReader, EncryptedWriter) {
        let (read_half, write_half) = self.stream.into_split();
        (
            EncryptedReader {
                reader: read_half,
                recv_cipher: self.recv_cipher,
                recv_buf: self.recv_buf,
            },
            EncryptedWriter {
                writer: write_half,
                send_cipher: self.send_cipher,
                send_buf: self.send_buf,
            },
        )
    }
}

/// Read half of an `EncryptedStream`.
pub struct EncryptedReader {
    reader: OwnedReadHalf,
    recv_cipher: CipherState,
    recv_buf: Vec<u8>,
}

impl EncryptedReader {
    /// Reads, authenticates, decrypts in place, and decodes the next `LanFrame`.
    pub async fn recv_frame(&mut self) -> Result<LanFrame, LanError> {
        recv_and_decode_frame(&mut self.reader, &mut self.recv_cipher, &mut self.recv_buf).await
    }
}

/// Write half of an `EncryptedStream`.
pub struct EncryptedWriter {
    writer: OwnedWriteHalf,
    send_cipher: CipherState,
    send_buf: Vec<u8>,
}

impl EncryptedWriter {
    /// Encrypts in place and writes a single `LanFrame` in one contiguous `write_all`.
    pub async fn send_frame(&mut self, frame: &LanFrame) -> Result<(), LanError> {
        encode_and_send_frame(&mut self.writer, &mut self.send_cipher, &mut self.send_buf, frame)
            .await
    }

    /// Gracefully shuts down the underlying TCP write half.
    pub async fn shutdown(&mut self) {
        let _ = self.writer.shutdown().await;
    }
}

async fn encode_and_send_frame<W>(
    writer: &mut W,
    cipher: &mut CipherState,
    send_buf: &mut Vec<u8>,
    frame: &LanFrame,
) -> Result<(), LanError>
where
    W: AsyncWrite + Unpin,
{
    send_buf.clear();
    send_buf.extend_from_slice(&[0u8; 4]);
    frame.encode_into(send_buf)?;
    cipher.encrypt_in_place_framed(send_buf)?;
    writer.write_all(send_buf).await?;
    Ok(())
}

async fn recv_and_decode_frame<R>(
    reader: &mut R,
    cipher: &mut CipherState,
    recv_buf: &mut Vec<u8>,
) -> Result<LanFrame, LanError>
where
    R: AsyncRead + Unpin,
{
    read_raw_frame_into(reader, recv_buf, MAX_LAN_FRAME_BYTES).await?;
    cipher.decrypt_in_place(recv_buf)?;
    LanFrame::decode(recv_buf)
}

/// Executes the client side of the 2-roundtrip HKDF + HMAC mutual authentication handshake.
pub async fn handshake_client(
    mut stream: TcpStream,
    local_device_id: &str,
    local_platform: DevicePlatform,
    local_listen_port: u16,
    pairing_secret: &str,
    timeout: Duration,
) -> Result<(PeerIdentity, EncryptedStream), LanError> {
    let _ = stream.set_nodelay(true);
    let peer_listen_port = stream.peer_addr().ok().map(|addr| addr.port());

    let res = tokio::time::timeout(timeout, async {
        // Roundtrip 1: Client -> Server Hello
        let nonce_a = random_nonce()?;
        let client_hello = ClientHello {
            version: LAN_PROTOCOL_VERSION,
            device_id: local_device_id.to_string(),
            platform: local_platform,
            nonce_a,
            listen_port: local_listen_port,
        };
        write_json_handshake(&mut stream, &client_hello).await?;

        // Roundtrip 1: Server -> Client ServerHello
        let server_hello: ServerHello = read_json_handshake(&mut stream).await?;
        if server_hello.version != LAN_PROTOCOL_VERSION {
            return Err(LanError::Protocol(format!(
                "unsupported LAN protocol version {}",
                server_hello.version
            )));
        }
        validate_device_id(&server_hello.device_id)
            .map_err(|_| LanError::Protocol("remote server sent invalid device_id".to_string()))?;
        if server_hello.device_id == local_device_id {
            return Err(LanError::PeerRejected(
                "remote peer has the same device_id as local node".to_string(),
            ));
        }

        let keys = derive_session_keys(pairing_secret, &nonce_a, &server_hello.nonce_b)?;

        // Verify server MAC in constant time before revealing client MAC.
        if let Err(err) = verify_handshake_mac(
            &keys.auth_key,
            ROLE_SERVER,
            local_device_id,
            &server_hello.device_id,
            &nonce_a,
            &server_hello.nonce_b,
            &server_hello.mac_s,
        ) {
            let _ = stream.shutdown().await;
            return Err(err);
        }

        // Roundtrip 2: Client -> Server ClientAuth
        let mac_c = compute_handshake_mac(
            &keys.auth_key,
            ROLE_CLIENT,
            local_device_id,
            &server_hello.device_id,
            &nonce_a,
            &server_hello.nonce_b,
        );
        write_json_handshake(&mut stream, &ClientAuth { mac_c }).await?;

        // Roundtrip 2: Server -> Client ServerAuthResult
        let auth_result: ServerAuthResult = read_json_handshake(&mut stream).await?;
        if !auth_result.accepted {
            let _ = stream.shutdown().await;
            return Err(LanError::AuthFailed);
        }

        let identity = PeerIdentity {
            device_id: server_hello.device_id,
            platform: server_hello.platform,
            listen_port: peer_listen_port,
        };
        let encrypted = EncryptedStream {
            stream,
            send_cipher: CipherState::new(&keys.key_c2s),
            recv_cipher: CipherState::new(&keys.key_s2c),
            send_buf: Vec::new(),
            recv_buf: Vec::new(),
        };
        Ok((identity, encrypted))
    })
    .await;

    match res {
        Ok(inner) => inner,
        Err(_) => Err(LanError::Timeout("LAN client handshake timed out".to_string())),
    }
}

/// Executes the server side of the 2-roundtrip HKDF + HMAC mutual authentication handshake.
pub async fn handshake_server(
    mut stream: TcpStream,
    local_device_id: &str,
    local_platform: DevicePlatform,
    pairing_secret: &str,
    timeout: Duration,
) -> Result<(PeerIdentity, EncryptedStream), LanError> {
    let _ = stream.set_nodelay(true);

    let res = tokio::time::timeout(timeout, async {
        // Roundtrip 1: Client -> Server Hello
        let client_hello: ClientHello = read_json_handshake(&mut stream).await?;
        if client_hello.version != LAN_PROTOCOL_VERSION {
            let _ = stream.shutdown().await;
            return Err(LanError::Protocol(format!(
                "unsupported LAN protocol version {}",
                client_hello.version
            )));
        }
        if validate_device_id(&client_hello.device_id).is_err() {
            let _ = stream.shutdown().await;
            return Err(LanError::Protocol(
                "remote client sent invalid device_id".to_string(),
            ));
        }
        if client_hello.device_id == local_device_id {
            let _ = stream.shutdown().await;
            return Err(LanError::PeerRejected(
                "rejected self-connection with identical device_id".to_string(),
            ));
        }

        // Roundtrip 1: Server -> Client ServerHello
        let nonce_b = random_nonce()?;
        let keys = derive_session_keys(pairing_secret, &client_hello.nonce_a, &nonce_b)?;
        let mac_s = compute_handshake_mac(
            &keys.auth_key,
            ROLE_SERVER,
            &client_hello.device_id,
            local_device_id,
            &client_hello.nonce_a,
            &nonce_b,
        );
        let server_hello = ServerHello {
            version: LAN_PROTOCOL_VERSION,
            device_id: local_device_id.to_string(),
            platform: local_platform,
            nonce_b,
            mac_s,
        };
        write_json_handshake(&mut stream, &server_hello).await?;

        // Roundtrip 2: Client -> Server ClientAuth
        let client_auth: ClientAuth = match read_json_handshake(&mut stream).await {
            Ok(auth) => auth,
            Err(LanError::Io(_)) => {
                // Client closed cleanly after failing server MAC verification.
                return Err(LanError::AuthFailed);
            }
            Err(err) => return Err(err),
        };

        if verify_handshake_mac(
            &keys.auth_key,
            ROLE_CLIENT,
            &client_hello.device_id,
            local_device_id,
            &client_hello.nonce_a,
            &nonce_b,
            &client_auth.mac_c,
        )
        .is_err()
        {
            let _ = write_json_handshake(
                &mut stream,
                &ServerAuthResult {
                    accepted: false,
                    reason: Some("authentication failed".to_string()),
                },
            )
            .await;
            let _ = stream.shutdown().await;
            return Err(LanError::AuthFailed);
        }

        // Roundtrip 2: Server -> Client ServerAuthResult
        write_json_handshake(
            &mut stream,
            &ServerAuthResult {
                accepted: true,
                reason: None,
            },
        )
        .await?;

        let identity = PeerIdentity {
            device_id: client_hello.device_id,
            platform: client_hello.platform,
            listen_port: (client_hello.listen_port > 0).then_some(client_hello.listen_port),
        };
        let encrypted = EncryptedStream {
            stream,
            send_cipher: CipherState::new(&keys.key_s2c),
            recv_cipher: CipherState::new(&keys.key_c2s),
            send_buf: Vec::new(),
            recv_buf: Vec::new(),
        };
        Ok((identity, encrypted))
    })
    .await;

    match res {
        Ok(inner) => inner,
        Err(_) => Err(LanError::Timeout("LAN server handshake timed out".to_string())),
    }
}

async fn write_json_handshake<W, T>(writer: &mut W, value: &T) -> Result<(), LanError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = serde_json::to_vec(value)
        .map_err(|err| LanError::Protocol(format!("failed to encode handshake message: {err}")))?;
    write_raw_frame(writer, &payload, MAX_HANDSHAKE_FRAME_BYTES).await
}

async fn read_json_handshake<R, T>(reader: &mut R) -> Result<T, LanError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let payload = read_raw_frame(reader, MAX_HANDSHAKE_FRAME_BYTES).await?;
    serde_json::from_slice(&payload)
        .map_err(|err| LanError::Protocol(format!("invalid handshake JSON: {err}")))
}

/// Reads a `[u32 BE len][payload]` frame into a reusable `buf`, strictly enforcing
/// `max_bytes` BEFORE growing `buf`.
pub(crate) async fn read_raw_frame_into<R>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<(), LanError>
where
    R: AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let frame_len = u32::from_be_bytes(len_buf) as usize;
    if frame_len == 0 {
        return Err(LanError::Protocol("received zero-length frame".to_string()));
    }
    if frame_len > max_bytes {
        return Err(LanError::FrameTooLarge {
            actual: frame_len,
            limit: max_bytes,
        });
    }
    buf.resize(frame_len, 0);
    reader.read_exact(buf).await?;
    Ok(())
}

/// Reads a `[u32 BE len][payload]` frame, strictly enforcing `max_bytes` BEFORE allocating.
pub(crate) async fn read_raw_frame<R>(reader: &mut R, max_bytes: usize) -> Result<Vec<u8>, LanError>
where
    R: AsyncRead + Unpin,
{
    let mut payload = Vec::new();
    read_raw_frame_into(reader, &mut payload, max_bytes).await?;
    Ok(payload)
}

/// Writes a `[u32 BE len][payload]` frame after checking `max_bytes`.
pub(crate) async fn write_raw_frame<W>(
    writer: &mut W,
    payload: &[u8],
    max_bytes: usize,
) -> Result<(), LanError>
where
    W: AsyncWrite + Unpin,
{
    if payload.is_empty() {
        return Err(LanError::Protocol(
            "cannot write zero-length frame".to_string(),
        ));
    }
    if payload.len() > max_bytes {
        return Err(LanError::FrameTooLarge {
            actual: payload.len(),
            limit: max_bytes,
        });
    }
    let len_u32 = u32::try_from(payload.len()).map_err(|_| LanError::FrameTooLarge {
        actual: payload.len(),
        limit: max_bytes,
    })?;
    writer.write_all(&len_u32.to_be_bytes()).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    async fn loopback_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (client, server) = tokio::join!(TcpStream::connect(addr), listener.accept());
        (client.expect("connect"), server.expect("accept").0)
    }

    #[tokio::test]
    async fn mutual_handshake_and_encrypted_frame_exchange_succeed() {
        let (client_sock, server_sock) = loopback_pair().await;
        let secret = "shared-lan-secret-1234";

        let (client_res, server_res) = tokio::join!(
            handshake_client(
                client_sock,
                "mac-alpha",
                DevicePlatform::Macos,
                48787,
                secret,
                DEFAULT_HANDSHAKE_TIMEOUT,
            ),
            handshake_server(
                server_sock,
                "win-beta",
                DevicePlatform::Windows,
                secret,
                DEFAULT_HANDSHAKE_TIMEOUT,
            )
        );

        let (server_id, mut client_stream) = client_res.expect("client handshake");
        let (client_id, mut server_stream) = server_res.expect("server handshake");
        assert_eq!(server_id.device_id, "win-beta");
        assert_eq!(server_id.platform, DevicePlatform::Windows);
        assert_eq!(client_id.device_id, "mac-alpha");
        assert_eq!(client_id.listen_port, Some(48787));

        let ping = LanFrame::Ping { ts_ms: 42_000 };
        client_stream.send_frame(&ping).await.expect("send ping");
        assert_eq!(server_stream.recv_frame().await.expect("recv ping"), ping);

        let pong = LanFrame::Pong { ts_ms: 42_000 };
        server_stream.send_frame(&pong).await.expect("send pong");
        assert_eq!(client_stream.recv_frame().await.expect("recv pong"), pong);
    }

    #[tokio::test]
    async fn wrong_secret_fails_mutual_auth_cleanly() {
        let (client_sock, server_sock) = loopback_pair().await;

        let (client_res, server_res) = tokio::join!(
            handshake_client(
                client_sock,
                "mac-alpha",
                DevicePlatform::Macos,
                48787,
                "secret-alpha-1111",
                DEFAULT_HANDSHAKE_TIMEOUT,
            ),
            handshake_server(
                server_sock,
                "win-beta",
                DevicePlatform::Windows,
                "secret-beta-2222",
                DEFAULT_HANDSHAKE_TIMEOUT,
            )
        );

        assert!(matches!(client_res, Err(LanError::AuthFailed)));
        assert!(matches!(server_res, Err(LanError::AuthFailed)));
    }

    #[tokio::test]
    async fn forged_client_auth_mac_is_rejected_by_server() {
        let (mut raw_client, server_sock) = loopback_pair().await;

        let server_task = tokio::spawn(async move {
            handshake_server(
                server_sock,
                "win-beta",
                DevicePlatform::Windows,
                "shared-secret-9999",
                DEFAULT_HANDSHAKE_TIMEOUT,
            )
            .await
        });

        let hello = ClientHello {
            version: LAN_PROTOCOL_VERSION,
            device_id: "forged-client".to_string(),
            platform: DevicePlatform::Linux,
            nonce_a: [0x11u8; 32],
            listen_port: 49999,
        };
        write_json_handshake(&mut raw_client, &hello)
            .await
            .expect("send hello");
        let _server_hello: ServerHello = read_json_handshake(&mut raw_client)
            .await
            .expect("read server hello");

        // Send forged ClientAuth MAC.
        write_json_handshake(&mut raw_client, &ClientAuth { mac_c: [0x00u8; 32] })
            .await
            .expect("send bad mac_c");

        let auth_result: ServerAuthResult = read_json_handshake(&mut raw_client)
            .await
            .expect("read rejected result");
        assert!(!auth_result.accepted);

        let server_res = server_task.await.expect("join server");
        assert!(matches!(server_res, Err(LanError::AuthFailed)));
    }

    #[tokio::test]
    async fn rejects_oversized_frame_header_before_allocating() {
        let (mut writer, mut reader) = loopback_pair().await;
        let bad_len = (MAX_LAN_FRAME_BYTES as u32) + 1;
        writer
            .write_all(&bad_len.to_be_bytes())
            .await
            .expect("write header");
        writer.flush().await.expect("flush");

        let err = read_raw_frame(&mut reader, MAX_LAN_FRAME_BYTES)
            .await
            .expect_err("oversized frame must fail");
        assert!(matches!(
            err,
            LanError::FrameTooLarge {
                actual,
                limit: MAX_LAN_FRAME_BYTES
            } if actual == MAX_LAN_FRAME_BYTES + 1
        ));
    }

    #[tokio::test]
    async fn rejects_same_device_id_connection() {
        let (client_sock, server_sock) = loopback_pair().await;
        let (client_res, server_res) = tokio::join!(
            handshake_client(
                client_sock,
                "same-device",
                DevicePlatform::Macos,
                48787,
                "shared-secret-9999",
                DEFAULT_HANDSHAKE_TIMEOUT,
            ),
            handshake_server(
                server_sock,
                "same-device",
                DevicePlatform::Macos,
                "shared-secret-9999",
                DEFAULT_HANDSHAKE_TIMEOUT,
            )
        );
        assert!(client_res.is_err());
        assert!(matches!(server_res, Err(LanError::PeerRejected(_))));
    }
}
