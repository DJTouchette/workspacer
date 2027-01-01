//! Drivers that take turns. An agent that writes faster than it is read always
//! has another line ready, and tokio hears of new requests only between two
//! polls of its tasks: with a few such agents a request waited for a minute.

use std::time::{Duration, Instant};

/// How long a driver reads on before the others have their turn.
const TURN: Duration = Duration::from_millis(2);

pub(crate) struct Yielding(Instant);

impl Yielding {
    pub(crate) fn new() -> Self {
        Self(Instant::now())
    }

    /// Called before each thing a driver waits for.
    pub(crate) async fn let_others(&mut self) {
        if self.0.elapsed() >= TURN {
            tokio::task::yield_now().await;
            self.0 = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without the turns each of them goes on for 128 lines, and 61 such rounds
    /// pass before anybody looks for a request.
    #[tokio::test]
    async fn a_request_is_heard_while_agents_always_have_more_to_say() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let busy: Vec<_> = (0..40)
            .map(|_| {
                tokio::spawn(async {
                    let mut turns = Yielding::new();
                    loop {
                        turns.let_others().await;
                        // A line that is ready, and what is done with it.
                        tokio::task::coop::consume_budget().await;
                        let began = Instant::now();
                        while began.elapsed() < Duration::from_micros(200) {}
                    }
                })
            })
            .collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let began = Instant::now();
            let mut stream = std::net::TcpStream::connect(address).unwrap();
            stream.write_all(b"?").unwrap();
            stream.read_exact(&mut [0]).unwrap();
            began.elapsed()
        });
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.read_exact(&mut [0]).await.unwrap();
        stream.write_all(b"!").await.unwrap();
        while !client.is_finished() {
            tokio::task::yield_now().await;
        }
        let waited = client.join().unwrap();
        busy.iter().for_each(|task| task.abort());
        assert!(waited < Duration::from_secs(1), "{waited:?}");
    }
}
