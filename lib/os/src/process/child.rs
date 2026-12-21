//! Child-process pipes and exit handling on the shared I/O runtimes.

use std::{io, process::ExitStatus, time::Duration};

use tokio::{
	io::{AsyncBufReadExt as _, AsyncRead, AsyncWriteExt as _, BufReader},
	process::{Child, ChildStdin},
};

/// Waits up to `grace` for a child to exit, then kills and reaps it.
///
/// # Errors
/// Returns an error when the child cannot be reaped.
pub async fn reap(mut child: Child, grace: Duration) -> io::Result<ExitStatus> {
	if let Ok(Ok(status)) = tokio::time::timeout(grace, child.wait()).await {
		return Ok(status);
	}
	let _ = child.start_kill();
	child.wait().await
}

/// Writes queued items in order; `bytes` returning `None` stops and closes
/// stdin.
///
/// `bytes` selects each item's wire bytes without copying, allowing request
/// metadata and cancellation policy to stay with the caller. Child stdin is
/// unbuffered. Items and the callback must be `Send` so the future can run on
/// the shared runtime.
///
/// # Errors
/// Returns the failing item and write error; queued items after it are not
/// written.
pub async fn write_queued<T: Send>(
	mut stdin: ChildStdin,
	queue: flume::Receiver<T>,
	mut bytes: impl FnMut(&T) -> Option<&[u8]> + Send,
) -> Result<(), (T, io::Error)> {
	while let Ok(item) = queue.recv_async().await {
		let Some(data) = bytes(&item) else { break };
		if let Err(error) = stdin.write_all(data).await {
			return Err((item, error));
		}
	}
	Ok(())
}

/// Reads byte lines, removing LF and its preceding CR, including an
/// unterminated last line.
///
/// Reuses its line buffer; parsing, UTF-8 handling and retained-tail limits
/// belong to `on_line`. A final CR without an LF is part of the last line.
/// The reader and callback must be `Send` so the future can run on the shared
/// runtime.
///
/// # Errors
/// Returns the first read or callback error, without delivering a partial
/// failed read.
pub async fn read_lines(
	reader: impl AsyncRead + Unpin + Send,
	mut on_line: impl FnMut(&[u8]) -> io::Result<()> + Send,
) -> io::Result<()> {
	let mut reader = BufReader::new(reader);
	let mut line = Vec::new();
	loop {
		line.clear();
		if reader.read_until(b'\n', &mut line).await? == 0 {
			return Ok(());
		}
		let text = line
			.strip_suffix(b"\n")
			.map_or(line.as_slice(), |text| text.strip_suffix(b"\r").unwrap_or(text));
		on_line(text)?;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn byte_lines_preserve_empty_invalid_utf8_and_unterminated_lines() {
		let mut lines = Vec::new();
		read_lines(&b"first\r\n\n\xff\nlast\r"[..], |line| {
			lines.push(line.to_vec());
			Ok(())
		})
		.await
		.unwrap();
		assert_eq!(lines, vec![b"first".to_vec(), Vec::new(), vec![0xff], b"last\r".to_vec()]);
	}

	#[tokio::test]
	async fn byte_lines_stop_on_callback_error() {
		let mut seen = 0;
		let error = read_lines(&b"first\nsecond\n"[..], |_| {
			seen += 1;
			Err(io::Error::new(io::ErrorKind::InvalidData, "stop"))
		})
		.await
		.unwrap_err();
		assert_eq!(seen, 1);
		assert_eq!(error.kind(), io::ErrorKind::InvalidData);
	}

	#[cfg(unix)]
	#[tokio::test]
	async fn queued_stdin_keeps_order_and_closes_when_the_queue_ends() {
		use std::process::Stdio;

		use tokio::io::AsyncReadExt as _;

		let mut child = tokio::process::Command::new("sh")
			.args(["-c", "cat"])
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.spawn()
			.unwrap();
		let (tx, rx) = flume::unbounded();
		tx.send(String::from("first\n")).unwrap();
		tx.send(String::from("second\n")).unwrap();
		drop(tx);
		write_queued(child.stdin.take().unwrap(), rx, |line| Some(line.as_bytes()))
			.await
			.unwrap();
		let mut output = Vec::new();
		child
			.stdout
			.take()
			.unwrap()
			.read_to_end(&mut output)
			.await
			.unwrap();
		assert_eq!(output, b"first\nsecond\n");
		assert!(reap(child, Duration::from_secs(1)).await.unwrap().success());
	}

	#[cfg(unix)]
	#[tokio::test]
	async fn queued_stdin_returns_the_failed_items_metadata() {
		use std::process::Stdio;

		let mut child = tokio::process::Command::new("sh")
			.args(["-c", "exit 0"])
			.stdin(Stdio::piped())
			.spawn()
			.unwrap();
		let stdin = child.stdin.take().unwrap();
		child.wait().await.unwrap();
		let (tx, rx) = flume::unbounded();
		tx.send((42, String::from("request\n"))).unwrap();
		drop(tx);
		let ((id, line), _) = write_queued(stdin, rx, |(_, line)| Some(line.as_bytes()))
			.await
			.unwrap_err();
		assert_eq!(id, 42);
		assert_eq!(line, "request\n");
	}

	#[cfg(unix)]
	#[tokio::test]
	async fn reap_kills_and_waits_after_grace() {
		let child = tokio::process::Command::new("sh")
			.args(["-c", "exec sleep 30"])
			.spawn()
			.unwrap();
		let status = reap(child, Duration::ZERO).await.unwrap();
		assert!(!status.success());
	}
}
