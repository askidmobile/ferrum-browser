//! Anonymous pipe pairs shared by the renderer transport, tooling and tests.
use std::io::{self, Read, Write};

/// A connected anonymous pipe pair as streaming objects: the read end comes
/// first, the write end second. Callers stay platform-independent.
pub type PipePair = (Box<dyn Read + Send>, Box<dyn Write + Send>);

/// Creates the anonymous byte pipe pair used for renderer IPC. On Windows it is
/// the sandbox transport pipe with its 4 MiB kernel buffer, so measurements and
/// tests see the real transport geometry; elsewhere it is a plain anonymous pipe
/// from the standard library.
pub fn pair() -> io::Result<PipePair> {
    #[cfg(windows)]
    {
        let (read, write) = crate::sandbox::pipe()?;
        Ok((Box::new(std::fs::File::from(read)), Box::new(std::fs::File::from(write))))
    }
    #[cfg(not(windows))]
    {
        let (read, write) = std::io::pipe()?;
        Ok((Box::new(read), Box::new(write)))
    }
}
