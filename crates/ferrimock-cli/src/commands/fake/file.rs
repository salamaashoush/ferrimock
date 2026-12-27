//! Files of every format, by their name.

use std::path::Path;

use crate::commands::ui;
use ferrimock::services::fake_file::{FakeFile, FakeFileRequest, generate_file};

/// Where a file goes once it is made.
#[derive(Debug, Clone, Default)]
pub struct Target {
    pub output: Option<String>,
    pub count: usize,
    pub base64: bool,
    pub data_uri: bool,
    pub open: bool,
}

/// `5MB`, `10KiB`, or bytes.
pub fn size(raw: &str) -> Result<usize, String> {
    let at = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    let (number, unit) = raw.split_at(at);
    let unit = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" => 1000,
        "m" | "mb" => 1_000_000,
        "kib" => 1024,
        "mib" => 1024 * 1024,
        _ => return Err("expected a size such as `5MB`, `10KiB` or `2048`".into()),
    };
    number
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_mul(unit))
        .ok_or_else(|| "expected a size such as `5MB`, `10KiB` or `2048`".into())
}

pub fn write(request: &FakeFileRequest, target: &Target) -> anyhow::Result<()> {
    let count = target.count.max(1);
    let has_text = target.base64 || target.data_uri;
    let output = match &target.output {
        Some(output) => Some(output.clone()),
        None if has_text => None,
        // The name is where it goes, but nothing is lost for that.
        None if request.name.contains('.') => {
            for index in 0..count {
                let path = numbered(&request.name, index, count);
                if Path::new(&path).exists() {
                    anyhow::bail!("{path} is there already; `-o {path}` replaces it");
                }
            }
            Some(request.name.clone())
        }
        None => anyhow::bail!(
            "say where it goes, as in `ferrimock fake file invoice.{0}` or `-o FILE`",
            request.name
        ),
    };
    for index in 0..count {
        let file = generate_file(request)?;
        match &output {
            Some(output) => save(&file, &numbered(output, index, count), target.open)?,
            None if target.data_uri => println!("{}", file.data_uri()),
            None => println!("{}", file.base64()),
        }
    }
    Ok(())
}

fn save(file: &FakeFile, path: &str, open: bool) -> anyhow::Result<()> {
    if let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, &file.bytes)?;
    crate::say!("{}", ui::success(&format!("Saved to {}", ui::path(path))));
    if open {
        let _ = open::that(path);
    }
    Ok(())
}

/// Where the nth file of a batch goes. `%n` in the path is the index.
pub fn numbered(template: &str, index: usize, count: usize) -> String {
    let width = count.to_string().len();
    let number = format!("{:0width$}", index + 1);
    if template.contains("%n") {
        return template.replace("%n", &number);
    }
    if count == 1 {
        return template.to_string();
    }
    match template.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}-{number}.{extension}"),
        None => format!("{template}-{number}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_read_with_and_without_a_unit() {
        assert_eq!(size("2048"), Ok(2048));
        assert_eq!(size("5MB"), Ok(5_000_000));
        assert_eq!(size("10 KiB"), Ok(10_240));
        for wrong in ["", "MB", "5 parsecs", "-1", "99999999999999999999"] {
            assert!(size(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_file_that_is_there_is_not_written_over() {
        let place = std::env::temp_dir().join(format!("ferrimock-{}", std::process::id()));
        std::fs::create_dir_all(&place).unwrap();
        let path = place.join("orders.csv").to_string_lossy().into_owned();
        let request = FakeFileRequest {
            name: path.clone(),
            rows: Some(1),
            ..FakeFileRequest::default()
        };
        write(&request, &Target::default()).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("id,"));
        std::fs::write(&path, "mine").unwrap();
        assert!(write(&request, &Target::default()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
        std::fs::remove_dir_all(&place).unwrap();
    }
}
