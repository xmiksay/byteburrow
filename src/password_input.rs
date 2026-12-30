//! Reading a new password for CLI commands without it ever being a CLI
//! argument (which would land in shell history and `ps`).

use anyhow::{Context, Result, bail};
use secrecy::{ExposeSecret, SecretString};
use std::io::{BufRead, IsTerminal};

/// Read a new password: a hidden prompt asked twice when stdin is a TTY,
/// otherwise a single line from stdin (for scripts: `echo pw | cli user add`).
pub fn read_new_password() -> Result<SecretString> {
    if std::io::stdin().is_terminal() {
        let first = SecretString::from(
            rpassword::prompt_password("Password: ").context("reading password")?,
        );
        let second = SecretString::from(
            rpassword::prompt_password("Repeat password: ").context("reading password")?,
        );
        if first.expose_secret() != second.expose_secret() {
            bail!("passwords do not match");
        }
        validate(first)
    } else {
        read_password_line(std::io::stdin().lock())
    }
}

/// Read a secret that is pasted, not invented (an S3 secret access key): a
/// hidden prompt asked once on a TTY, otherwise one line from stdin.
pub fn read_secret(prompt: &str) -> Result<SecretString> {
    if std::io::stdin().is_terminal() {
        validate(SecretString::from(
            rpassword::prompt_password(prompt).context("reading secret")?,
        ))
    } else {
        read_password_line(std::io::stdin().lock())
    }
}

/// Read one line (trailing `\n`/`\r\n` stripped) as the password.
pub fn read_password_line(mut input: impl BufRead) -> Result<SecretString> {
    let mut line = zeroize::Zeroizing::new(String::new());
    input
        .read_line(&mut line)
        .context("reading password from stdin")?;
    let password = SecretString::from(line.trim_end_matches(['\n', '\r']));
    validate(password)
}

fn validate(password: SecretString) -> Result<SecretString> {
    if password.expose_secret().is_empty() {
        bail!("password must not be empty");
    }
    Ok(password)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_first_line_without_newline() {
        let pw = read_password_line("s3cret pass\r\nignored\n".as_bytes()).unwrap();
        assert_eq!(pw.expose_secret(), "s3cret pass");
    }

    #[test]
    fn rejects_empty_input() {
        assert!(read_password_line("".as_bytes()).is_err());
        assert!(read_password_line("\n".as_bytes()).is_err());
    }
}
