use codex_protocol::error::SandboxErr;
use codex_protocol::exec_output::ExecToolCallOutput;
use codex_protocol::exec_output::StreamOutput;
use codex_protocol::sandbox::SandboxType;

const DIAGNOSTICS: &[&str] = &[
    "bwrap: loopback: Failed RTM_NEWADDR:",
    "bwrap: loopback: Failed RTM_NEWLINK:",
    "bwrap: setting up uid map: Permission denied",
    "bwrap: Creating new namespace failed:",
    "bwrap: No permissions to create a new namespace",
    "bwrap: No permissions to create new namespace",
];

/// Unified exec merges both streams. Treat only a standalone launcher diagnostic
/// as a setup failure. A process can imitate stderr, so this cannot prove whether
/// the payload ran or which host setting caused the failure.
pub(crate) fn bubblewrap_setup_failure(kind: SandboxType, output: &ExecToolCallOutput) -> bool {
    output.stdout.text.is_empty()
        && !output.timed_out
        && bubblewrap_setup_text(kind, output.exit_code, &output.aggregated_output.text)
}

pub(crate) fn bubblewrap_setup_text(kind: SandboxType, exit_code: i32, text: &str) -> bool {
    let line = text.trim_end_matches(['\r', '\n']);
    kind == SandboxType::LinuxSeccomp
        && exit_code == 1
        && !line.contains(['\r', '\n'])
        && DIAGNOSTICS.iter().any(|prefix| line.starts_with(prefix))
}

/// Wait for the final, classified item instead of streaming private launcher
/// details. Keep at most a partial diagnostic prefix between preview frames.
#[derive(Default)]
pub(crate) struct LauncherPreview {
    prefix: Vec<u8>,
    matched: bool,
}

impl LauncherPreview {
    pub(crate) fn filter(state: &mut Option<Self>, chunk: Vec<u8>) -> Option<Vec<u8>> {
        let Some(candidate) = state else {
            return Some(chunk);
        };
        let bytes = if candidate.prefix.is_empty() {
            chunk
        } else {
            let mut bytes = std::mem::take(&mut candidate.prefix);
            bytes.extend(chunk);
            bytes
        };
        if candidate.matched || DIAGNOSTICS.iter().any(|d| bytes.starts_with(d.as_bytes())) {
            candidate.matched = true;
            // Suppress only the candidate line. Other output must still stream.
            let end = bytes.iter().position(|byte| *byte == b'\n')? + 1;
            *state = None;
            (end < bytes.len()).then(|| bytes[end..].to_vec())
        } else if DIAGNOSTICS.iter().any(|d| d.as_bytes().starts_with(&bytes)) {
            candidate.prefix = bytes;
            None
        } else {
            *state = None;
            Some(bytes)
        }
    }
}

pub(crate) fn setup_failure_output() -> ExecToolCallOutput {
    let text = SandboxErr::BubblewrapSetup.to_string();
    ExecToolCallOutput {
        exit_code: 1,
        stderr: StreamOutput::new(text.clone()),
        aggregated_output: StreamOutput::new(text),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_setup_preview_preserves_normal_split_output() {
        let mut preview = Some(LauncherPreview::default());
        assert!(LauncherPreview::filter(&mut preview, b"bw".to_vec()).is_none());
        assert_eq!(
            LauncherPreview::filter(&mut preview, b"idth".to_vec()),
            Some(b"bwidth".to_vec())
        );
        let mut diagnostic = Some(LauncherPreview::default());
        assert!(
            LauncherPreview::filter(
                &mut diagnostic,
                b"bwrap: Creating new namespace failed: ".to_vec()
            )
            .is_none()
        );
        assert_eq!(
            LauncherPreview::filter(
                &mut diagnostic,
                b"/synthetic/private\nordinary output".to_vec()
            ),
            Some(b"ordinary output".to_vec())
        );
        let more = b"bwrap: ordinary text".to_vec();
        assert_eq!(
            LauncherPreview::filter(&mut preview, more.clone()),
            Some(more)
        );
    }

    #[test]
    fn sandbox_setup_only_recognizes_isolated_linux_launcher_failures() {
        let linux = SandboxType::LinuxSeccomp;
        let mut output = ExecToolCallOutput {
            exit_code: 1,
            ..Default::default()
        };
        for text in [
            "Permission denied",
            "bwrap: execvp /synthetic/private: Permission denied",
            "payload: bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted",
            "bwrap: Creating new namespace failed: permission denied\nother output",
        ] {
            output.aggregated_output = StreamOutput::new(text.to_owned());
            assert!(!bubblewrap_setup_failure(linux, &output));
        }
        for text in [
            "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\r\n",
            "bwrap: loopback: Failed RTM_NEWLINK: Permission denied",
            "bwrap: setting up uid map: Permission denied",
            "bwrap: Creating new namespace failed: Operation not permitted",
            "bwrap: No permissions to create a new namespace, see /synthetic/private",
        ] {
            output.aggregated_output = StreamOutput::new(text.to_owned());
            assert!(bubblewrap_setup_failure(linux, &output));
            assert!(!bubblewrap_setup_failure(SandboxType::None, &output));
        }
        output.exit_code = 0;
        assert!(!bubblewrap_setup_failure(linux, &output));
        output.exit_code = 1;
        output.timed_out = true;
        assert!(!bubblewrap_setup_failure(linux, &output));
        output.timed_out = false;
        output.stdout = StreamOutput::new("payload".to_owned());
        assert!(!bubblewrap_setup_failure(linux, &output));
    }
}
