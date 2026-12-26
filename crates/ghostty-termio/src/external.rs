//! A backend with no pty and no child (gjetr): the program runs elsewhere.
//! The embedder feeds its output through [`crate::termio::Output`] and gets
//! what the terminal writes (keys, pastes, replies) through a sink.

use std::{sync::Arc, time::Instant};

use ghostty_apprt::runtime_api::{ExternalIo, WriteOrigin};

/// The backend. Resizes and focus changes are the embedder's to forward.
pub struct External {
    sink: Arc<dyn ExternalIo>,
}

/// Nothing lives on the IO thread for this backend.
pub struct ThreadData;

impl ThreadData {
    pub fn next_deadline(&self) -> Option<Instant> {
        None
    }
}

impl External {
    pub fn new(sink: Arc<dyn ExternalIo>) -> External {
        External { sink }
    }

    pub fn fence(&mut self, token: u64) {
        self.sink.fence(token);
    }

    pub fn queue_write(&mut self, data: &[u8], linefeed: bool, origin: WriteOrigin) {
        if data.is_empty() {
            return;
        }
        if linefeed && data.contains(&b'\r') {
            let mut buf = Vec::with_capacity(data.len() + 8);
            for &ch in data {
                buf.push(ch);
                if ch == b'\r' {
                    buf.push(b'\n');
                }
            }
            self.sink.write(&buf, origin);
        } else {
            self.sink.write(data, origin);
        }
    }
}
