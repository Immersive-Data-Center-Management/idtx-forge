//! Two-client provider-neutral relay. Run with `--features net --example relay`.
#[cfg(feature = "net")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::{net::TcpListener, sync::mpsc::sync_channel, time::Duration};
    use tungstenite::{Message, protocol::WebSocketConfig};
    let address = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:8765".into());
    let listener = TcpListener::bind(&address)?;
    eprintln!("relay listening on {address}; waiting for two clients");
    let mut clients = Vec::new();
    for _ in 0..2 {
        let (stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(Duration::from_millis(10)))?;
        stream.set_write_timeout(Some(Duration::from_millis(100)))?;
        clients.push(tungstenite::accept_with_config(stream, Some(WebSocketConfig::default()
            .max_message_size(Some(idtx_media::abi::MAX_MESSAGE_BYTES))
            .max_frame_size(Some(idtx_media::abi::MAX_MESSAGE_BYTES))))?);
    }
    let (a_tx, a_rx) = sync_channel::<Message>(4);
    let (b_tx, b_rx) = sync_channel::<Message>(4);
    std::thread::scope(|scope| {
        for (mut ws, tx, rx) in [(clients.remove(0), b_tx, a_rx), (clients.remove(0), a_tx, b_rx)] {
            scope.spawn(move || loop {
                for _ in 0..4 {
                    let Ok(message) = rx.try_recv() else { break };
                    if ws.send(message).is_err() { return; }
                }
                match ws.read() {
                    Ok(message @ (Message::Text(_) | Message::Binary(_))) => { let _ = tx.try_send(message); }
                    Ok(Message::Close(_)) => return,
                    Ok(_) => {},
                    Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {},
                    Err(_) => return,
                }
            });
        }
    });
    Ok(())
}
#[cfg(not(feature = "net"))]
fn main() { eprintln!("build this example with --features net"); }
