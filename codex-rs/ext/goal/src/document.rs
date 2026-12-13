use sha2::Digest;
use sha2::Sha256;
use tokio::io::AsyncReadExt;

pub const MAX_GOAL_DOCUMENT_BYTES: u64 = 1024 * 1024;

/// Read only the canonical, bounded, content-addressed document.
pub async fn read_managed_goal_document(
    home: &std::path::Path,
    metadata: &codex_state::ThreadGoalDocument,
) -> Result<String, &'static str> {
    if metadata.mission_revision < 1
        || !(1..=MAX_GOAL_DOCUMENT_BYTES as i64).contains(&metadata.byte_length)
        || metadata.sha256.len() != 64
        || !metadata
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("invalid managed Goal document metadata");
    }
    let expected = std::path::PathBuf::from("managed-goals")
        .join(metadata.thread_id.to_string())
        .join(format!(
            "mission-{}-{}.md",
            metadata.mission_revision, metadata.sha256
        ));
    if std::path::Path::new(&metadata.path).as_os_str() != expected.as_os_str() {
        return Err("invalid managed Goal document path");
    }
    let home = tokio::fs::canonicalize(home)
        .await
        .map_err(|_| "failed to resolve Goal state home")?;
    let path = home.join(expected);
    let resolved = tokio::fs::canonicalize(&path)
        .await
        .map_err(|_| "failed to resolve Goal document")?;
    if resolved != path {
        return Err("managed Goal document path is redirected");
    }
    let entry = tokio::fs::symlink_metadata(&path)
        .await
        .map_err(|_| "failed to stat Goal document")?;
    if !entry.is_file() || entry.len() != metadata.byte_length as u64 {
        return Err("managed Goal document is not a matching regular file");
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| "failed to open Goal document")?;
    let file_metadata = file
        .metadata()
        .await
        .map_err(|_| "failed to stat Goal document")?;
    if !file_metadata.is_file() || file_metadata.len() != metadata.byte_length as u64 {
        return Err("managed Goal document is not a matching regular file");
    }
    let mut bytes = Vec::new();
    file.take(MAX_GOAL_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "failed to read Goal document")?;
    if bytes.len() as i64 != metadata.byte_length
        || format!("{:x}", Sha256::digest(&bytes)) != metadata.sha256
    {
        return Err("managed Goal document bytes do not match metadata");
    }
    let content =
        String::from_utf8(bytes).map_err(|_| "managed Goal document is not valid UTF-8")?;
    if content.trim().is_empty() {
        return Err("managed Goal document is blank");
    }
    Ok(content)
}
