use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions, PgSslMode};
use sqlx::Executor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn pg_msg(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(tag);
    let len = i32::try_from(payload.len() + 4).expect("message length fits in i32");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn notification_msg(pid: i32, channel: &str, payload: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&pid.to_be_bytes());
    body.extend_from_slice(channel.as_bytes());
    body.push(0);
    body.extend_from_slice(payload.as_bytes());
    body.push(0);
    pg_msg(b'A', &body)
}

fn command_complete(tag: &str) -> Vec<u8> {
    let mut body = tag.as_bytes().to_vec();
    body.push(0);
    pg_msg(b'C', &body)
}

fn ready_for_query() -> Vec<u8> {
    pg_msg(b'Z', b"I")
}

#[derive(Clone, Copy)]
enum Conn2Behavior {
    DropOnListen,
    StallOnListen,
}

async fn spawn_pg_wire_server(behavior: Conn2Behavior) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let conn_num = Arc::new(AtomicUsize::new(0));

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let n = conn_num.fetch_add(1, Ordering::SeqCst) + 1;
            tokio::spawn(async move {
                let mut len_buf = [0u8; 4];
                if sock.read_exact(&mut len_buf).await.is_err() {
                    return;
                }
                let len = usize::try_from(i32::from_be_bytes(len_buf)).unwrap_or(0);
                let mut startup_body = vec![0u8; len.saturating_sub(4)];
                if sock.read_exact(&mut startup_body).await.is_err() {
                    return;
                }

                let mut handshake = Vec::new();
                handshake.extend_from_slice(&pg_msg(b'R', &0i32.to_be_bytes()));
                handshake.extend_from_slice(&ready_for_query());
                if sock.write_all(&handshake).await.is_err() {
                    return;
                }

                loop {
                    let mut tag = [0u8; 1];
                    if sock.read_exact(&mut tag).await.is_err() {
                        return;
                    }
                    let mut qlen_buf = [0u8; 4];
                    if sock.read_exact(&mut qlen_buf).await.is_err() {
                        return;
                    }
                    let qlen = usize::try_from(i32::from_be_bytes(qlen_buf)).unwrap_or(0);
                    let mut qbody = vec![0u8; qlen.saturating_sub(4)];
                    if sock.read_exact(&mut qbody).await.is_err() {
                        return;
                    }
                    if tag[0] == b'X' {
                        return;
                    }
                    if tag[0] != b'Q' {
                        continue;
                    }
                    let sql = String::from_utf8_lossy(&qbody);

                    if n == 2 && sql.contains("LISTEN") {
                        match behavior {
                            Conn2Behavior::DropOnListen => {
                                let _ = sock.shutdown().await;
                                return;
                            }
                            Conn2Behavior::StallOnListen => {
                                // Stall until the client cancels the future and closes the socket
                                let mut drain = [0u8; 16];
                                let _ = sock.read(&mut drain).await;
                                return;
                            }
                        }
                    }

                    let mut resp = Vec::new();
                    if sql.contains("SELECT 1") {
                        let payload = if n == 1 {
                            "before-drop"
                        } else {
                            "after-reconnect"
                        };
                        resp.extend_from_slice(&notification_msg(1234, "events", payload));
                        resp.extend_from_slice(&command_complete("SELECT 1"));
                    } else if sql.contains("LISTEN") {
                        resp.extend_from_slice(&command_complete("LISTEN"));
                    } else {
                        resp.extend_from_slice(&command_complete("OK"));
                    }
                    resp.extend_from_slice(&ready_for_query());
                    if sock.write_all(&resp).await.is_err() {
                        return;
                    }

                    if n == 1 && sql.contains("SELECT 1") {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        let _ = sock.shutdown().await;
                        return;
                    }
                }
            });
        }
    });

    addr
}

#[tokio::test]
async fn pglistener_preserves_buffer_tx_across_failed_listen_reconnect() {
    let addr = spawn_pg_wire_server(Conn2Behavior::DropOnListen).await;
    let opts = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(addr.port())
        .username("postgres")
        .database("postgres")
        .ssl_mode(PgSslMode::Disable);

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .test_before_acquire(false)
        .connect_with(opts)
        .await
        .unwrap();

    let mut listener = PgListener::connect_with(&pool).await.unwrap();
    listener.listen("events").await.unwrap();

    listener.execute("SELECT 1").await.unwrap();
    let n1 = listener
        .next_buffered()
        .expect("notification before reconnect should be buffered");
    assert_eq!(n1.payload(), "before-drop");

    let reconnect_res = listener.try_recv().await.unwrap();
    assert!(reconnect_res.is_none());

    listener.execute("SELECT 1").await.unwrap();
    let n2 = listener
        .next_buffered()
        .expect("notification after failed LISTEN reconnect should still be buffered");
    assert_eq!(n2.payload(), "after-reconnect");
}

#[tokio::test]
async fn pglistener_preserves_buffer_tx_when_listen_reconnect_is_cancelled() {
    let addr = spawn_pg_wire_server(Conn2Behavior::StallOnListen).await;
    let opts = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(addr.port())
        .username("postgres")
        .database("postgres")
        .ssl_mode(PgSslMode::Disable);

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .test_before_acquire(false)
        .connect_with(opts)
        .await
        .unwrap();

    let mut listener = PgListener::connect_with(&pool).await.unwrap();
    listener.listen("events").await.unwrap();

    listener.execute("SELECT 1").await.unwrap();
    assert_eq!(listener.next_buffered().unwrap().payload(), "before-drop");

    // Conn 1 drops, try_recv() enters eager reconnect on Conn 2 which stalls on LISTEN;
    // cancel via timeout while connect_if_needed() is suspended at LISTEN.await.
    let timed_out = tokio::time::timeout(Duration::from_millis(80), listener.try_recv()).await;
    assert!(timed_out.is_err(), "expected timeout during stalled LISTEN");

    // Next query / reconnect uses Conn 3 and must still retain notification buffering.
    listener.execute("SELECT 1").await.unwrap();
    let n2 = listener
        .next_buffered()
        .expect("notification after cancelled LISTEN reconnect should still be buffered");
    assert_eq!(n2.payload(), "after-reconnect");
}
