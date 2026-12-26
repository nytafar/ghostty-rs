//! Backend implementations (`termio/backend.zig`). A backend is responsible
//! for owning the pty behavior and providing read/write capabilities.

use std::sync::Arc;

use ghostty_apprt::runtime_api::WriteOrigin;
use ghostty_renderer::size::{GridSize, ScreenSize};
use ghostty_terminal::terminal::Terminal;

use crate::{
    exec::{self, Exec},
    external::{self, External},
    sinks::SurfaceMailbox,
    state::SharedState,
    termio::Output,
};

/// The kinds of backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Exec,
    External,
}

/// Configuration for the various backend types.
pub enum Config {
    /// Exec uses posix exec to run a command with a pty.
    Exec(exec::Config),
}

/// Backend implementations.
pub enum Backend {
    Exec(Exec),
    External(External),
}

impl Backend {
    pub fn new(config: Config) -> Result<Backend, exec::Error> {
        match config {
            Config::Exec(cfg) => Ok(Backend::Exec(Exec::new(cfg)?)),
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Backend::Exec(_) => Kind::Exec,
            Backend::External(_) => Kind::External,
        }
    }

    pub fn init_terminal(&mut self, t: &mut Terminal) {
        match self {
            Backend::Exec(e) => e.init_terminal(t),
            Backend::External(_) => {}
        }
    }

    pub fn thread_enter(
        &mut self,
        output: Arc<Output>,
        surface_mailbox: Arc<dyn SurfaceMailbox>,
        renderer_state: SharedState,
    ) -> Result<ThreadData, exec::Error> {
        match self {
            Backend::Exec(e) => Ok(ThreadData::Exec(e.thread_enter(
                output,
                surface_mailbox,
                renderer_state,
            )?)),
            Backend::External(_) => Ok(ThreadData::External(external::ThreadData)),
        }
    }

    pub fn thread_exit(&mut self, td: &mut ThreadData) {
        match (self, td) {
            (Backend::Exec(e), ThreadData::Exec(td)) => e.thread_exit(td),
            _ => {}
        }
    }

    pub fn focus_gained(&mut self, td: &mut ThreadData, focused: bool) {
        match (self, td) {
            (Backend::Exec(e), ThreadData::Exec(td)) => e.focus_gained(td, focused),
            _ => {}
        }
    }

    pub fn resize(
        &mut self,
        grid_size: GridSize,
        screen_size: ScreenSize,
    ) -> Result<(), exec::Error> {
        match self {
            Backend::Exec(e) => e.resize(grid_size, screen_size),
            Backend::External(_) => Ok(()),
        }
    }

    pub fn queue_write(&mut self, td: &mut ThreadData, data: &[u8], linefeed: bool) {
        match (self, td) {
            (Backend::Exec(e), ThreadData::Exec(td)) => e.queue_write(td, data, linefeed),
            (Backend::External(e), _) => e.queue_write(data, linefeed, WriteOrigin::Reply),
            _ => {}
        }
    }

    /// See `Termio::fence`.
    pub fn fence(&mut self, _td: &mut ThreadData, token: u64) {
        if let Backend::External(e) = self {
            e.fence(token);
        }
    }

    /// See `Termio::queue_input`.
    pub fn queue_input(&mut self, td: &mut ThreadData, data: &[u8], linefeed: bool) {
        match (self, td) {
            (Backend::External(e), _) => e.queue_write(data, linefeed, WriteOrigin::Input),
            (b, td) => b.queue_write(td, data, linefeed),
        }
    }
}

/// Termio thread data. See `termio::ThreadData` for docs.
pub enum ThreadData {
    Exec(exec::ThreadData),
    External(external::ThreadData),
}

impl ThreadData {
    pub fn kind(&self) -> Kind {
        match self {
            ThreadData::Exec(_) => Kind::Exec,
            ThreadData::External(_) => Kind::External,
        }
    }

    pub fn as_exec(&self) -> Option<&exec::ThreadData> {
        match self {
            ThreadData::Exec(e) => Some(e),
            ThreadData::External(_) => None,
        }
    }

    pub fn as_exec_mut(&mut self) -> Option<&mut exec::ThreadData> {
        match self {
            ThreadData::Exec(e) => Some(e),
            ThreadData::External(_) => None,
        }
    }

    /// `ThreadData.changeConfig`: nothing to do for the exec backend.
    pub fn change_config(&mut self, _config: &crate::termio::DerivedConfig) {}
}
