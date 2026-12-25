//! Cross-platform asynchronous IPC: Unix domain sockets and Windows named pipes.

use std::io;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// One connected IPC stream.
pub struct IpcStream {
    inner: Inner,
}

enum Inner {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    PipeServer(tokio::net::windows::named_pipe::NamedPipeServer),
    #[cfg(windows)]
    PipeClient(tokio::net::windows::named_pipe::NamedPipeClient),
}

impl IpcStream {
    /// Connect to an existing socket or named pipe on this host.
    #[cfg(unix)]
    pub async fn connect(address: impl AsRef<Path>) -> io::Result<Self> {
        let stream = tokio::net::UnixStream::connect(address.as_ref()).await?;
        Ok(Self {
            inner: Inner::Unix(stream),
        })
    }

    /// Connect to an existing socket or named pipe on this host.
    #[cfg(windows)]
    pub async fn connect(address: impl AsRef<Path>) -> io::Result<Self> {
        let client = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(address.as_ref().as_os_str())?;
        Ok(Self {
            inner: Inner::PipeClient(client),
        })
    }
}

impl AsyncRead for IpcStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match &mut this.inner {
            #[cfg(unix)]
            Inner::Unix(stream) => Pin::new(stream).poll_read(context, buffer),
            #[cfg(windows)]
            Inner::PipeServer(stream) => Pin::new(stream).poll_read(context, buffer),
            #[cfg(windows)]
            Inner::PipeClient(stream) => Pin::new(stream).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for IpcStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match &mut this.inner {
            #[cfg(unix)]
            Inner::Unix(stream) => Pin::new(stream).poll_write(context, buffer),
            #[cfg(windows)]
            Inner::PipeServer(stream) => Pin::new(stream).poll_write(context, buffer),
            #[cfg(windows)]
            Inner::PipeClient(stream) => Pin::new(stream).poll_write(context, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match &mut this.inner {
            #[cfg(unix)]
            Inner::Unix(stream) => Pin::new(stream).poll_flush(context),
            #[cfg(windows)]
            Inner::PipeServer(stream) => Pin::new(stream).poll_flush(context),
            #[cfg(windows)]
            Inner::PipeClient(stream) => Pin::new(stream).poll_flush(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match &mut this.inner {
            #[cfg(unix)]
            Inner::Unix(stream) => Pin::new(stream).poll_shutdown(context),
            #[cfg(windows)]
            Inner::PipeServer(stream) => Pin::new(stream).poll_shutdown(context),
            #[cfg(windows)]
            Inner::PipeClient(stream) => Pin::new(stream).poll_shutdown(context),
        }
    }
}

/// A listening socket or named pipe server.
pub struct IpcListener {
    inner: ListenerInner,
}

enum ListenerInner {
    #[cfg(unix)]
    Unix {
        listener: tokio::net::UnixListener,
        path: std::path::PathBuf,
    },
    #[cfg(windows)]
    Pipe {
        pipe_name: String,
        server: tokio::net::windows::named_pipe::NamedPipeServer,
    },
}

impl IpcListener {
    /// Bind a Unix domain socket (0o600) or create the first named-pipe instance.
    #[cfg(unix)]
    pub fn bind(address: impl AsRef<Path>) -> io::Result<Self> {
        use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
        let path = address.as_ref().to_path_buf();
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            if metadata.file_type().is_socket() {
                let _ = std::fs::remove_file(&path);
            }
        }
        let listener = tokio::net::UnixListener::bind(&path)?;
        if let Err(error) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        Ok(Self {
            inner: ListenerInner::Unix { listener, path },
        })
    }

    /// Bind a Unix domain socket (0o600) or create the first named-pipe instance.
    #[cfg(windows)]
    pub fn bind(address: impl AsRef<Path>) -> io::Result<Self> {
        let pipe_name = address.as_ref().to_string_lossy().into_owned();
        let server = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&pipe_name)?;
        Ok(Self {
            inner: ListenerInner::Pipe { pipe_name, server },
        })
    }

    /// Accept one connection.
    #[cfg(unix)]
    pub async fn accept(&mut self) -> io::Result<IpcStream> {
        let ListenerInner::Unix { listener, .. } = &mut self.inner;
        let (stream, _address) = listener.accept().await?;
        Ok(IpcStream {
            inner: Inner::Unix(stream),
        })
    }

    /// Accept one connection.
    #[cfg(windows)]
    pub async fn accept(&mut self) -> io::Result<IpcStream> {
        let ListenerInner::Pipe { pipe_name, server } = &mut self.inner;
        let next =
            tokio::net::windows::named_pipe::ServerOptions::new().create(pipe_name.as_str())?;
        server.connect().await?;
        let connected = std::mem::replace(server, next);
        Ok(IpcStream {
            inner: Inner::PipeServer(connected),
        })
    }
}

impl Drop for IpcListener {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let ListenerInner::Unix { path, .. } = &self.inner;
            let _ = std::fs::remove_file(path);
        }
    }
}
