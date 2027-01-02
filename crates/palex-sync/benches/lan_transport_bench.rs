//! Baseline and post-optimization benchmark for LAN 256 KiB chunk encrypt/frame transport path.

use std::hint::black_box;
use std::time::Instant;

use palex_protocol::DevicePlatform;
use palex_sync::lan::{
    BLOB_CHUNK_SIZE, CipherState, DEFAULT_HANDSHAKE_TIMEOUT, LanFrame, handshake_client,
    handshake_server,
};
use tokio::net::{TcpListener, TcpStream};

const CHUNK_COUNT: usize = 256; // 256 * 256 KiB = 64 MiB
const RUNS: usize = 5;

fn make_chunk_payload() -> Vec<u8> {
    let mut data = vec![0u8; BLOB_CHUNK_SIZE];
    for (i, b) in data.iter_mut().enumerate() {
        *b = ((i * 31 + 17) & 0xff) as u8;
    }
    data
}

fn bench_cpu_frame_crypto(payload: &[u8]) {
    let key = [0x42u8; 32];
    let total_mib = (CHUNK_COUNT * BLOB_CHUNK_SIZE) as f64 / (1024.0 * 1024.0);
    let mut samples = Vec::with_capacity(RUNS);

    for _ in 0..RUNS {
        let mut enc = CipherState::new(&key);
        let mut dec = CipherState::new(&key);
        let frame = LanFrame::FileChunk {
            transfer_id: "tx-bench-0001".to_string(),
            file_index: 0,
            offset: 0,
            total_size: (CHUNK_COUNT * BLOB_CHUNK_SIZE) as u64,
            is_last: false,
            data: payload.to_vec(),
        };

        let t0 = Instant::now();
        for _ in 0..CHUNK_COUNT {
            let plain = frame.encode().expect("encode");
            let ct = enc.encrypt(&plain).expect("encrypt");
            let rt_plain = dec.decrypt(&ct).expect("decrypt");
            let rt_frame = LanFrame::decode(&rt_plain).expect("decode");
            black_box(rt_frame);
        }
        samples.push(t0.elapsed());
    }

    samples.sort();
    let median_s = samples[samples.len() / 2].as_secs_f64();
    let min_s = samples[0].as_secs_f64();
    println!(
        "{:<46} | min={:7.2} ms  median={:7.2} ms  ({:7.1} MiB/s)",
        "cpu_encode_encrypt_decrypt_decode (64 MiB)",
        min_s * 1000.0,
        median_s * 1000.0,
        total_mib / median_s
    );

    // Measure single-buffer in-place framed AEAD path used by EncryptedWriter/EncryptedReader.
    let mut inplace_samples = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let mut enc = CipherState::new(&key);
        let mut dec = CipherState::new(&key);
        let frame = LanFrame::FileChunk {
            transfer_id: "tx-bench-0001".to_string(),
            file_index: 0,
            offset: 0,
            total_size: (CHUNK_COUNT * BLOB_CHUNK_SIZE) as u64,
            is_last: false,
            data: payload.to_vec(),
        };
        let mut wire_buf = Vec::with_capacity(BLOB_CHUNK_SIZE + 128);
        let mut recv_buf = Vec::with_capacity(BLOB_CHUNK_SIZE + 128);

        let t0 = Instant::now();
        for _ in 0..CHUNK_COUNT {
            wire_buf.clear();
            wire_buf.extend_from_slice(&[0u8; 4]);
            frame.encode_into(&mut wire_buf).expect("encode_into");
            enc.encrypt_in_place_framed(&mut wire_buf)
                .expect("encrypt_in_place_framed");
            recv_buf.clear();
            recv_buf.extend_from_slice(&wire_buf[4..]);
            dec.decrypt_in_place(&mut recv_buf)
                .expect("decrypt_in_place");
            let rt_frame = LanFrame::decode(&recv_buf).expect("decode");
            black_box(rt_frame);
        }
        inplace_samples.push(t0.elapsed());
    }
    inplace_samples.sort();
    let in_median_s = inplace_samples[inplace_samples.len() / 2].as_secs_f64();
    let in_min_s = inplace_samples[0].as_secs_f64();
    println!(
        "{:<46} | min={:7.2} ms  median={:7.2} ms  ({:7.1} MiB/s)",
        "cpu_inplace_framed_aead_roundtrip (64 MiB)",
        in_min_s * 1000.0,
        in_median_s * 1000.0,
        total_mib / in_median_s
    );
}

async fn run_loopback_transfer(payload: &[u8]) -> std::time::Duration {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (client_sock, server_sock) = tokio::join!(TcpStream::connect(addr), listener.accept());
    let (client_sock, server_sock) = (client_sock.expect("connect"), server_sock.expect("accept").0);

    let secret = "lan-bench-shared-secret-2026";
    let (client_res, server_res) = tokio::join!(
        handshake_client(
            client_sock,
            "bench-client",
            DevicePlatform::Macos,
            48787,
            secret,
            DEFAULT_HANDSHAKE_TIMEOUT,
        ),
        handshake_server(
            server_sock,
            "bench-server",
            DevicePlatform::Windows,
            secret,
            DEFAULT_HANDSHAKE_TIMEOUT,
        ),
    );

    let (_, client_stream) = client_res.expect("client handshake");
    let (_, server_stream) = server_res.expect("server handshake");
    let (_, mut writer) = client_stream.into_split();
    let (mut reader, _) = server_stream.into_split();

    let total_size = (CHUNK_COUNT * BLOB_CHUNK_SIZE) as u64;
    let payload_owned = payload.to_vec();

    let t0 = Instant::now();
    let recv_task = tokio::spawn(async move {
        let mut received_bytes = 0usize;
        for _ in 0..CHUNK_COUNT {
            let frame = reader.recv_frame().await.expect("recv chunk");
            if let LanFrame::FileChunk { data, .. } = frame {
                received_bytes += data.len();
            }
        }
        received_bytes
    });

    for idx in 0..CHUNK_COUNT {
        let frame = LanFrame::FileChunk {
            transfer_id: "tx-bench-0001".to_string(),
            file_index: 0,
            offset: (idx * BLOB_CHUNK_SIZE) as u64,
            total_size,
            is_last: idx + 1 == CHUNK_COUNT,
            data: payload_owned.clone(),
        };
        writer.send_frame(&frame).await.expect("send chunk");
    }

    let got = recv_task.await.expect("join recv");
    assert_eq!(got, CHUNK_COUNT * BLOB_CHUNK_SIZE);
    t0.elapsed()
}

fn main() {
    let payload = make_chunk_payload();
    let total_mib = (CHUNK_COUNT * BLOB_CHUNK_SIZE) as f64 / (1024.0 * 1024.0);
    println!("--- LAN 256 KiB chunk transport benchmark ({CHUNK_COUNT} chunks = {total_mib:.0} MiB) ---");

    bench_cpu_frame_crypto(&payload);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    // Warmup.
    let _ = rt.block_on(run_loopback_transfer(&payload));

    let mut samples = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        samples.push(rt.block_on(run_loopback_transfer(&payload)));
    }
    samples.sort();
    let min_s = samples[0].as_secs_f64();
    let median_s = samples[samples.len() / 2].as_secs_f64();
    println!(
        "{:<46} | min={:7.2} ms  median={:7.2} ms  ({:7.1} MiB/s)",
        "tcp_loopback_send_recv_256k_chunks (64 MiB)",
        min_s * 1000.0,
        median_s * 1000.0,
        total_mib / median_s
    );
}
