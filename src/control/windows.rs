//! Native named-pipe security boundary; all protocol handling remains safe Rust.
use std::{
    io,
    path::{Path, PathBuf},
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Foundation::{
        LocalFree, ERROR_CONNECTION_ABORTED, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_NOT_CONNECTED,
    },
    Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SECURITY_ATTRIBUTES,
    },
};

fn create(path: &Path, first: bool) -> io::Result<NamedPipeServer> {
    // Protected DACL: object owner (the service identity), administrators, SYSTEM.
    let sddl: Vec<u16> = "D:P(A;;GA;;;OW)(A;;GA;;;BA)(A;;GA;;;SY)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the terminated UTF-16 input and output pointer remain valid for
    // the call. Windows allocates descriptor with LocalAlloc, freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: attributes and its Windows-allocated descriptor live throughout
    // pipe creation, which copies the security descriptor into the kernel object.
    let result = unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                path,
                (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
            )
    };
    // SAFETY: exactly the allocation returned by the conversion above; no
    // retained Rust reference or kernel operation uses this allocation now.
    unsafe {
        LocalFree(descriptor);
    }
    result
}

pub(super) fn transient_accept_error(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
        || matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(
                ERROR_CONNECTION_ABORTED
                    | ERROR_NO_DATA
                    | ERROR_PIPE_NOT_CONNECTED
                    | ERROR_PIPE_BUSY
            )
        )
}

pub struct Listener {
    replace_pending: bool,
    next: NamedPipeServer,
    path: PathBuf,
}
impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        if !super::instances::valid_endpoint(path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected local prts-mcp named pipe",
            ));
        }
        Ok(Self {
            next: create(path, true)?,
            replace_pending: false,
            path: path.to_owned(),
        })
    }

    fn rotate(&mut self) -> io::Result<NamedPipeServer> {
        // Keep ownership of the name even if replacement creation fails.
        self.replace_pending = true;
        let next = create(&self.path, false)?;
        self.replace_pending = false;
        Ok(std::mem::replace(&mut self.next, next))
    }

    pub async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        if self.replace_pending {
            self.rotate()?;
        }
        let connected = self.next.connect().await;
        self.finish_accept(connected)
    }

    fn finish_accept(&mut self, connected: io::Result<()>) -> io::Result<NamedPipeServer> {
        // A client can close before ConnectNamedPipe completes. Never retry
        // connect on that instance, even after a failed rotation.
        let pipe = self.rotate()?;
        connected.map(|()| pipe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use tokio::net::windows::named_pipe::ClientOptions;

    #[tokio::test]
    async fn aborted_client_is_replaced_before_next_connect() {
        let path = PathBuf::from(format!(r"\\.\pipe\prts-mcp-test-{}", uuid::Uuid::new_v4()));
        let mut listener = Listener::bind(&path).unwrap();
        let original = listener.next.as_raw_handle();
        let aborted = io::Error::from_raw_os_error(ERROR_NO_DATA as i32);
        let error = listener.finish_accept(Err(aborted)).unwrap_err();
        assert!(transient_accept_error(&error));
        assert_ne!(original, listener.next.as_raw_handle());
        let _client = ClientOptions::new().open(&path).unwrap();
        listener.accept().await.unwrap();
    }
}
