//! A stream socket named by a path (`AF_UNIX`), which Windows has too
//! (10 version 1803 on) but the standard library does not offer there.
//! Unlike a TCP port it is reachable only by who the file system lets at
//! the path.

use std::{
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

use socket2::{Domain, SockAddr, Socket, Type};

use super::net::{self, PollFd};

/// Connections waiting to be accepted.
const BACKLOG: i32 = 128;

fn socket() -> io::Result<Socket> {
    Socket::new(Domain::UNIX, Type::STREAM, None)
}

pub struct LocalListener(Socket);

impl LocalListener {
    /// Listens at `path`, which must not exist yet.
    pub fn bind(path: impl AsRef<Path>) -> io::Result<Self> {
        let socket = socket()?;
        socket.bind(&SockAddr::unix(path)?)?;
        socket.listen(BACKLOG)?;
        Ok(Self(socket))
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.0.set_nonblocking(nonblocking)
    }

    pub fn accept(&self) -> io::Result<LocalStream> {
        let (socket, _) = self.0.accept()?;
        Ok(LocalStream {
            socket,
            read_timeout: None,
        })
    }

    /// Waits at most `timeout` for a connection to accept.
    pub fn wait(&self, timeout: Duration) {
        // An early return costs the caller one more look.
        let _ = net::poll(&mut [PollFd::new(&self.0, true, false)], timeout);
    }
}

pub struct LocalStream {
    socket: Socket,
    read_timeout: Option<Duration>,
}

impl LocalStream {
    pub fn connect(path: impl AsRef<Path>) -> io::Result<Self> {
        let socket = socket()?;
        socket.connect(&SockAddr::unix(path)?)?;
        Ok(Self {
            socket,
            read_timeout: None,
        })
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.socket.set_nonblocking(nonblocking)
    }

    /// How long a read waits before it fails with
    /// [`io::ErrorKind::WouldBlock`]. It is waited out by polling: a
    /// Windows socket whose `SO_RCVTIMEO` expired is in no defined state.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        self.read_timeout = timeout;
    }

    /// Another handle of the same connection.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            socket: self.socket.try_clone()?,
            read_timeout: self.read_timeout,
        })
    }
}

impl Read for LocalStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(timeout) = self.read_timeout
            && net::poll(&mut [PollFd::new(&self.socket, true, false)], timeout)? == 0
        {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        (&self.socket).read(buffer)
    }
}

impl Write for LocalStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        (&self.socket).write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&self.socket).flush()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};

    use super::*;

    #[test]
    fn lines_go_both_ways_and_a_quiet_read_times_out() {
        let path = std::env::temp_dir().join(format!("he-local-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = LocalListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().err().map(|error| error.kind()),
            Some(io::ErrorKind::WouldBlock)
        );
        let mut client = LocalStream::connect(&path).unwrap();
        listener.wait(Duration::from_secs(5));
        let mut server = listener.accept().unwrap();
        server.set_nonblocking(false).unwrap();
        server.set_read_timeout(Some(Duration::from_millis(20)));
        let mut writer = server.try_clone().unwrap();
        let mut reader = BufReader::new(server);
        let mut line = String::new();
        assert_eq!(
            reader.read_line(&mut line).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        client.write_all(b"ping\n").unwrap();
        while reader.read_line(&mut line).is_err() {}
        assert_eq!(line, "ping\n");
        writeln!(writer, "pong").unwrap();
        let mut answer = [0; 5];
        client.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"pong\n");
        drop((reader, writer));
        assert_eq!(client.read(&mut answer).unwrap(), 0);
        std::fs::remove_file(&path).unwrap();
    }
}
