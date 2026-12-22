//! Temporary, authenticated transport test. Neither side opens a TUN.
//! A dedicated lane number keeps the test separate from production and probes.
use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::{
    net::TcpListener,
    task::JoinSet,
    time::{Instant, sleep, timeout},
};
use tokio_tungstenite::tungstenite::Message;

use super::{
    CONNECT, Dial, LINK_TEST, Listener, MAX_FRAME, MAX_LANES, Wire, receive_check, send_check,
};

const LIFETIME: Duration = Duration::from_secs(180);
const SETUP: Duration = Duration::from_secs(75);
const MAX_FRAMES: u32 = (512 * 1024 * 1024u32).div_ceil(MAX_FRAME as u32);
const ACK: &[u8] = b"OK";

async fn receive(wire: &mut Wire) -> Result<Bytes> {
    let Message::Binary(data) = timeout(CONNECT, wire.next())
        .await
        .context("link test stalled")?
        .context("link test interrupted")??
    else {
        anyhow::bail!("expected binary test message");
    };
    Ok(data)
}

async fn send_blocks(wire: &mut Wire, count: u32) -> Result<()> {
    for seq in 0..count {
        let mut data = vec![0; MAX_FRAME];
        data[..4].copy_from_slice(&seq.to_be_bytes());
        wire.send(Message::binary(data)).await?;
    }
    ensure!(receive(wire).await? == ACK, "missing transfer confirmation");
    Ok(())
}

async fn read_blocks(wire: &mut Wire, count: u32) -> Result<()> {
    for seq in 0..count {
        let data = receive(wire).await?;
        ensure!(
            data.len() == MAX_FRAME
                && data[..4] == seq.to_be_bytes()
                && data[4..] == [0; MAX_FRAME - 4],
            "link test block mismatch"
        );
    }
    wire.send(Message::Binary(Bytes::from_static(ACK))).await?;
    Ok(())
}

impl Listener {
    pub async fn test_listen(self: Arc<Self>, socket: TcpListener, mtu: u16) -> Result<()> {
        let mut tasks = JoinSet::new();
        let stop = sleep(LIFETIME);
        tokio::pin!(stop);
        println!(
            "Temporary Core link test on {} for 180s",
            socket.local_addr()?
        );
        loop {
            tokio::select! {
                _ = &mut stop => return Ok(()),
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                conn = socket.accept() => {
                    let (tcp, _) = conn?;
                    if tasks.len() >= 2 * usize::from(MAX_LANES) {
                        continue;
                    }
                    let server = self.clone();
                    tasks.spawn(async move {
                        let mut wire = timeout(CONNECT, async {
                            let (mut wire, _, peer, lane) = server.accept(tcp, mtu).await?;
                            ensure!(lane == LINK_TEST, "test listener only");
                            send_check(&mut wire).await?;
                            receive_check(&mut wire).await?;
                            wire.send(Message::binary(peer.hello(lane, mtu).to_vec())).await?;
                            Ok::<_, anyhow::Error>(wire)
                        }).await??;
                        // Other lanes may still be qualifying before the timed transfer.
                        let Some(Ok(Message::Binary(request))) = timeout(SETUP, wire.next()).await? else {
                            anyhow::bail!("missing transfer request");
                        };
                        let count = u32::from_be_bytes(request.as_ref().try_into()?);
                        ensure!((1..=MAX_FRAMES).contains(&count), "invalid test size");
                        send_blocks(&mut wire, count).await?;
                        read_blocks(&mut wire, count).await
                    });
                }
            }
        }
    }
}

impl Dial {
    pub async fn test_link(self: Arc<Self>, mtu: u16, lanes: u8, mib: u32) -> Result<()> {
        let frames = (mib * 1024 * 1024).div_ceil(u32::from(lanes) * MAX_FRAME as u32);
        let bytes = u64::from(frames) * MAX_FRAME as u64 * u64::from(lanes);
        let mut sockets = Vec::new();
        let mut tasks = JoinSet::new();
        let setup = Instant::now();
        for _ in 0..lanes {
            let dial = self.clone();
            tasks.spawn(async move {
                timeout(SETUP, dial.connect(LINK_TEST, mtu))
                    .await
                    .context("link test connect timeout")?
            });
        }
        while let Some(wire) = tasks.join_next().await {
            sockets.push(wire??);
            if sockets.len() == 1 {
                println!(
                    "first TLS connection ready in {:.3}s",
                    setup.elapsed().as_secs_f64()
                );
            }
        }
        println!(
            "setup: {lanes} TLS connections ready in {:.3}s",
            setup.elapsed().as_secs_f64()
        );
        for direction in ["download", "upload"] {
            let start = Instant::now();
            for mut wire in sockets.drain(..) {
                tasks.spawn(async move {
                    if direction == "download" {
                        wire.send(Message::binary(frames.to_be_bytes().to_vec()))
                            .await?;
                        read_blocks(&mut wire, frames).await?;
                    } else {
                        send_blocks(&mut wire, frames).await?;
                    }
                    Ok(wire)
                });
            }
            while let Some(wire) = tasks.join_next().await {
                sockets.push(wire??);
            }
            let elapsed = start.elapsed().as_secs_f64();
            let mbps = bytes as f64 * 8.0 / elapsed / 1e6;
            println!(
                "{direction}: {bytes} B over {lanes} TLS connections in {elapsed:.3}s, {mbps:.1} Mbit/s (no TUN)"
            );
        }
        Ok(())
    }
}
