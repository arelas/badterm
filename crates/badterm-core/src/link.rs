//! The two ends of a connection, whatever carries it: the [`NetEvent`]s it
//! reports and the [`Writer`] it hands over. `transport` (the `net`
//! feature) makes them over TCP, TLS, SSH and modems; a front end with a
//! carrier of its own (a web page's WebSocket) makes them itself, with
//! [`Writer::sink`].

use std::fmt;
use std::io;
#[cfg(feature = "net")]
use std::{
    io::Write,
    net::{Shutdown, TcpStream},
    sync::{Arc, Mutex},
};

/// Events produced by a connection thread.
#[derive(Debug)]
pub enum NetEvent {
    /// Connected; carries the handle used for writing.
    Connected(Writer),
    Data(Vec<u8>),
    /// Something worth telling the user, e.g. a newly trusted host key.
    Notice(String),
    /// The login needs an answer from the user.
    Prompt(AuthPrompt),
    /// The connection ended, with an error message if it failed.
    Closed(Option<String>),
}

/// What an [`AuthPrompt`] asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    /// The account password (worth offering to remember).
    Password,
    /// The passphrase of a private key file.
    Passphrase,
    /// A question from the server's keyboard-interactive login, such as a
    /// one-time code.
    Interactive,
}

/// A question the SSH login needs the user to answer. Answer it with
/// [`AuthPrompt::answer`]; dropping it unanswered cancels the login.
pub struct AuthPrompt {
    pub kind: PromptKind,
    /// A heading, e.g. "SSH login to bbs.example.com".
    pub title: String,
    /// Extra text from the server, or why the question is asked again.
    pub instructions: String,
    pub prompt: String,
    /// Whether the answer may be shown as it is typed.
    pub echo: bool,
    reply: Box<dyn FnOnce(Option<String>) + Send>,
}

impl AuthPrompt {
    /// A question whose answer goes to `reply`.
    pub fn new(
        kind: PromptKind,
        title: String,
        instructions: String,
        prompt: String,
        echo: bool,
        reply: impl FnOnce(Option<String>) + Send + 'static,
    ) -> AuthPrompt {
        AuthPrompt { kind, title, instructions, prompt, echo, reply: Box::new(reply) }
    }

    /// Reply with the answer, or `None` to cancel the login.
    pub fn answer(self, answer: Option<String>) {
        (self.reply)(answer)
    }
}

impl fmt::Debug for AuthPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthPrompt")
            .field("kind", &self.kind)
            .field("title", &self.title)
            .field("instructions", &self.instructions)
            .field("prompt", &self.prompt)
            .field("echo", &self.echo)
            .finish()
    }
}

/// What a [`Writer`] asks a connection task (SSH or TLS) to do.
#[cfg(feature = "net")]
pub(crate) enum Cmd {
    Data(Vec<u8>),
    Close,
}

/// What a [`Writer::sink`] is called with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outgoing<'a> {
    /// Send these bytes.
    Data(&'a [u8]),
    /// Hang up. The front end reports [`NetEvent::Closed`] once it has.
    Close,
}

/// The sending side of a connection.
pub struct Writer(pub(crate) WriterKind);

pub(crate) enum WriterKind {
    /// A front end's own carrier.
    Sink(Box<dyn Fn(Outgoing) + Send>),
    #[cfg(feature = "net")]
    Tcp(TcpStream),
    /// To a task that owns the connection (SSH, TLS).
    #[cfg(feature = "net")]
    Channel(tokio::sync::mpsc::UnboundedSender<Cmd>),
    /// A modem: the port, and the flag that tells its thread to hang up.
    #[cfg(feature = "net")]
    Serial(Mutex<Box<dyn serialport::SerialPort>>, Arc<std::sync::atomic::AtomicBool>),
}

impl fmt::Debug for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            WriterKind::Sink(_) => "Writer(sink)",
            #[cfg(feature = "net")]
            WriterKind::Tcp(_) => "Writer(TCP)",
            #[cfg(feature = "net")]
            WriterKind::Channel(_) => "Writer(channel)",
            #[cfg(feature = "net")]
            WriterKind::Serial(..) => "Writer(modem)",
        })
    }
}

impl Writer {
    /// A writer that hands what is sent to `f`, for a front end that
    /// carries the connection itself.
    pub fn sink(f: impl Fn(Outgoing) + Send + 'static) -> Writer {
        Writer(WriterKind::Sink(Box::new(f)))
    }

    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        match &mut self.0 {
            WriterKind::Sink(f) => {
                f(Outgoing::Data(data));
                Ok(())
            }
            #[cfg(feature = "net")]
            WriterKind::Tcp(s) => s.write_all(data),
            #[cfg(feature = "net")]
            WriterKind::Channel(tx) => tx
                .send(Cmd::Data(data.to_vec()))
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "connection closed")),
            #[cfg(feature = "net")]
            WriterKind::Serial(port, _) => crate::modem::write(port, data),
        }
    }

    /// Close the connection; the reading thread then reports `Closed`.
    pub fn shutdown(&self) {
        match &self.0 {
            WriterKind::Sink(f) => f(Outgoing::Close),
            #[cfg(feature = "net")]
            WriterKind::Tcp(s) => {
                let _ = s.shutdown(Shutdown::Both);
            }
            #[cfg(feature = "net")]
            WriterKind::Channel(tx) => {
                let _ = tx.send(Cmd::Close);
            }
            #[cfg(feature = "net")]
            WriterKind::Serial(_, stop) => stop.store(true, std::sync::atomic::Ordering::Relaxed),
        }
    }
}
