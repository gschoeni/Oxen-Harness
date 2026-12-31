//! Blocking pipe threads keep a stalled parent from pinning the Tokio runtime on shutdown.
use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::io::{self, BufRead, Write};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const LIMIT: usize = 8 * 1024 * 1024;
pub type Frame = io::Result<Option<Value>>;

fn read(mut input: impl BufRead, tx: mpsc::Sender<Frame>) -> io::Result<()> {
    use std::io::Read;
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let n = input
            .by_ref()
            .take((LIMIT + 1) as u64)
            .read_until(b'\n', &mut bytes)?;
        if n == 0 {
            return Ok(());
        }
        let value = if n > LIMIT {
            if bytes.last() != Some(&b'\n') {
                input.skip_until(b'\n')?;
            }
            None
        } else {
            if bytes.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            serde_json::from_slice(&bytes).ok()
        };
        if tx.blocking_send(Ok(value)).is_err() {
            return Ok(());
        }
    }
}

pub struct Pipes {
    pub input: mpsc::Receiver<Frame>,
    output: mpsc::Sender<Value>,
    pub closed: oneshot::Receiver<io::Result<()>>,
}
impl Pipes {
    pub fn open() -> Result<Self> {
        let (tx, input) = mpsc::channel(8);
        std::thread::Builder::new()
            .name("rpc-input".into())
            .spawn(move || {
                if let Err(error) = read(io::stdin().lock(), tx.clone()) {
                    if tx.blocking_send(Err(error)).is_err() {
                        eprintln!("RPC reader stopped after disconnect");
                    }
                }
            })?;
        let (output, mut rx) = mpsc::channel::<Value>(128);
        let (done, closed) = oneshot::channel();
        std::thread::Builder::new()
            .name("rpc-output".into())
            .spawn(move || {
                let result = (|| -> io::Result<()> {
                    let mut writer = io::BufWriter::new(io::stdout().lock());
                    while let Some(value) = rx.blocking_recv() {
                        serde_json::to_writer(&mut writer, &value)?;
                        writer.write_all(b"\n")?;
                        writer.flush()?;
                    }
                    Ok(())
                })();
                if done.send(result).is_err() {
                    eprintln!("RPC output closed after disconnect");
                }
            })?;
        Ok(Self {
            input,
            output,
            closed,
        })
    }

    pub async fn send(&self, v: Value) -> Result<()> {
        tokio::time::timeout(Duration::from_secs(10), self.output.send(v))
            .await
            .context("RPC stdout stalled")?
            .map_err(|_| anyhow!("RPC stdout closed"))
    }
    pub async fn finish(self) -> Result<()> {
        drop(self.output);
        tokio::time::timeout(Duration::from_secs(3), self.closed)
            .await
            .context("timed out flushing RPC output")?
            .context("RPC writer exited")?
            .context("flushing RPC output")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_reader_recovers_after_oversize_and_invalid_utf8() {
        let mut bytes = vec![b'a'; LIMIT + 1];
        bytes.extend_from_slice(b"{}\n\xff\n");
        bytes.extend_from_slice("{\"text\":\"\u{2028}\u{2029}🚀\"}\r\n".as_bytes());
        let (tx, mut rx) = mpsc::channel(3);
        read(io::BufReader::with_capacity(1_024, bytes.as_slice()), tx).unwrap();
        assert!(rx.try_recv().unwrap().unwrap().is_none());
        assert!(rx.try_recv().unwrap().unwrap().is_none());
        assert_eq!(
            rx.try_recv().unwrap().unwrap().unwrap()["text"],
            "\u{2028}\u{2029}🚀"
        );
    }
}
