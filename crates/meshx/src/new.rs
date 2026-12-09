//! Functions for creating new projects from git repositories

use std::path::Path;

use anyhow::{Context as _, bail};
use tokio::process::Command;
use tracing::{debug, error, info, instrument};

/// Copy `subfolder` of a cloned template into `output_dir`
#[instrument(level = "debug", skip_all)]
pub(crate) async fn extract_subfolder(
    source_dir: &Path,
    output_dir: &Path,
    subfolder: &str,
) -> anyhow::Result<()> {
    let subfolder_path = source_dir.join(subfolder);

    let metadata = tokio::fs::metadata(&subfolder_path)
        .await
        .with_context(|| format!("subfolder '{subfolder}' does not exist in cloned repository"))?;
    if !metadata.is_dir() {
        bail!("subfolder '{subfolder}' is not a directory");
    }

    info!(subfolder = %subfolder, "extracting subfolder");
    copy_dir_recursive(&subfolder_path, output_dir).await?;
    info!(subfolder, "successfully extracted subfolder");
    Ok(())
}

/// Clone a repository from a git URL into `output_dir`, at `git_ref` if given
/// (a branch, tag or commit SHA), and drop its `.git` directory.
///
/// NOTE: This requires the `git` command to be available in the system PATH. This should
/// already be checked by the doctor command.
#[instrument(level = "debug", skip_all)]
pub(crate) async fn clone_template(
    url: &str,
    output_dir: &Path,
    git_ref: Option<&str>,
) -> anyhow::Result<()> {
    debug!(url, output_dir = %output_dir.display(), git_ref, "cloning repository");
    info!(url, "cloning git repository");

    // Neither may be read as a git option.
    if url.starts_with('-') {
        bail!("invalid repository URL '{url}'");
    }
    if git_ref.is_some_and(|r| r.is_empty() || r.starts_with('-')) {
        bail!("invalid git reference '{}'", git_ref.unwrap_or_default());
    }

    let output_dir_str = output_dir.to_string_lossy();
    let mut clone_args = vec!["clone"];
    // Without a ref a shallow clone is enough and much faster. A ref may be a
    // commit SHA that is not at the tip of any branch, so then the full history
    // is fetched and the ref resolved by the checkout below.
    if git_ref.is_none() {
        clone_args.extend(["--depth", "1"]);
    }
    clone_args.extend(["--", url, &output_dir_str]);
    run_git(clone_args, None, "git clone failed").await?;

    if let Some(git_ref) = git_ref {
        info!(git_ref, "checking out git reference");
        run_git(
            ["checkout", "--quiet", git_ref],
            Some(output_dir),
            "git checkout failed",
        )
        .await?;
    }

    info!(output_dir = %output_dir.display(), "successfully cloned repository");

    // Remove .git directory to avoid confusion
    let git_dir = output_dir.join(".git");
    if git_dir.exists() {
        debug!("removing .git directory from cloned repository");
        tokio::fs::remove_dir_all(&git_dir)
            .await
            .context("failed to remove .git directory")?;
    }

    Ok(())
}

async fn run_git<I, S>(
    args: I,
    current_dir: Option<&Path>,
    failure_message: &str,
) -> anyhow::Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut cmd = Command::new("git");
    cmd.args(args);
    // Never prompt for credentials: a private or mistyped URL fails instead of
    // hanging, which matters most in non-interactive runs.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(current_dir) = current_dir {
        cmd.current_dir(current_dir);
    }

    let output = cmd
        .output()
        .await
        .with_context(|| format!("failed to execute git command: {failure_message}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        error!(stderr = %stderr, failure_message);
        bail!("{failure_message}: {stderr}");
    }
}

/// Recursively copy a directory using tokio::fs. Note that the boxing is necessary to allow for async recursion.
pub(crate) fn copy_dir_recursive<'a>(
    src: impl AsRef<std::path::Path> + Send + 'a,
    dst: impl AsRef<std::path::Path> + Send + 'a,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let src = src.as_ref();
        let dst = dst.as_ref();

        let src_metadata = tokio::fs::metadata(src)
            .await
            .with_context(|| format!("Failed to read source path: {src}", src = src.display()))?;

        if !src_metadata.is_dir() {
            bail!("Source is not a directory: {src}", src = src.display());
        }

        tokio::fs::create_dir_all(dst)
            .await
            .with_context(|| format!("Failed to create directory: {dst}", dst = dst.display()))?;

        let mut entries = tokio::fs::read_dir(src)
            .await
            .with_context(|| format!("Failed to read directory: {src}", src = src.display()))?;

        while let Some(entry) = entries
            .next_entry()
            .await
            .context("Failed to read directory entry")?
        {
            let path = entry.path();
            let name = entry.file_name();
            let dst_path = dst.join(&name);

            // Skip .git directories
            if name == ".git" {
                debug!("Skipping .git directory");
                continue;
            }

            let metadata = entry
                .metadata()
                .await
                .context("Failed to read entry metadata")?;

            if metadata.is_dir() {
                copy_dir_recursive(&path, &dst_path).await?;
            } else {
                tokio::fs::copy(&path, &dst_path).await.with_context(|| {
                    format!(
                        "Failed to copy file {} to {}",
                        path.display(),
                        dst_path.display()
                    )
                })?;
            }
        }

        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::clone_template;
    use tokio::process::Command;

    async fn git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .await
            .expect("git command should run");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// A repo with two commits on `main`: the first tagged `v1.0.0`, the
    /// second also on branch `feature/test-ref`. Returns both commit SHAs.
    async fn init_test_repo() -> (tempfile::TempDir, PathBuf, String) {
        let tempdir = tempfile::tempdir().unwrap();
        let repo = tempdir.path().join("template");
        tokio::fs::create_dir(&repo).await.unwrap();

        git(&repo, &["init", "-q", "-b", "main"]).await;
        git(&repo, &["config", "user.name", "test"]).await;
        git(&repo, &["config", "user.email", "test@example.com"]).await;
        git(&repo, &["config", "commit.gpgsign", "false"]).await;
        git(&repo, &["config", "tag.gpgsign", "false"]).await;

        // Check files out byte for byte. Without this, Git on Windows
        // (core.autocrlf) turns the README's "\n" into "\r\n" on clone.
        tokio::fs::write(repo.join(".gitattributes"), "* -text\n")
            .await
            .unwrap();
        tokio::fs::write(repo.join("README.md"), "first\n")
            .await
            .unwrap();
        git(&repo, &["add", ".gitattributes", "README.md"]).await;
        git(&repo, &["commit", "-q", "-m", "first"]).await;
        let first = git(&repo, &["rev-parse", "HEAD"]).await;
        git(&repo, &["tag", "v1.0.0"]).await;

        tokio::fs::write(repo.join("README.md"), "second\n")
            .await
            .unwrap();
        git(&repo, &["commit", "-q", "-am", "second"]).await;
        git(&repo, &["branch", "feature/test-ref"]).await;

        (tempdir, repo, first)
    }

    async fn clone_readme(repo: &Path, git_ref: Option<&str>) -> String {
        let clone_dir = repo.parent().unwrap().join("clone");
        clone_template(&repo.to_string_lossy(), &clone_dir, git_ref)
            .await
            .expect("clone should succeed");
        assert!(!clone_dir.join(".git").exists());
        tokio::fs::read_to_string(clone_dir.join("README.md"))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn clone_template_supports_commit_refs() {
        let (_tmp, repo, first) = init_test_repo().await;
        assert_eq!(clone_readme(&repo, Some(&first)).await, "first\n");
    }

    #[tokio::test]
    async fn clone_template_supports_branch_refs() {
        let (_tmp, repo, _) = init_test_repo().await;
        assert_eq!(
            clone_readme(&repo, Some("feature/test-ref")).await,
            "second\n"
        );
    }

    #[tokio::test]
    async fn clone_template_supports_tag_refs() {
        let (_tmp, repo, _) = init_test_repo().await;
        assert_eq!(clone_readme(&repo, Some("v1.0.0")).await, "first\n");
    }

    #[tokio::test]
    async fn clone_template_without_ref_clones_default_branch_tip() {
        let (_tmp, repo, _) = init_test_repo().await;
        assert_eq!(clone_readme(&repo, None).await, "second\n");
    }

    #[tokio::test]
    async fn clone_template_rejects_unknown_refs() {
        let (_tmp, repo, _) = init_test_repo().await;
        let clone_dir = repo.parent().unwrap().join("clone");
        let err = clone_template(&repo.to_string_lossy(), &clone_dir, Some("no-such-ref"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("git checkout failed"), "{err}");
    }

    #[tokio::test]
    async fn clone_template_rejects_option_like_input() {
        let (_tmp, repo, _) = init_test_repo().await;
        let clone_dir = repo.parent().unwrap().join("clone");
        let url = repo.to_string_lossy();
        assert!(
            clone_template(&url, &clone_dir, Some("--orphan=x"))
                .await
                .is_err()
        );
        assert!(
            clone_template("--upload-pack=touch /tmp/x", &clone_dir, None)
                .await
                .is_err()
        );
        assert!(!clone_dir.exists());
    }
}
