//! Pure batch-rename planning and validation for the live preview modal.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use regex::Regex;

static EDITOR_RENAME_COUNTER: AtomicU64 = AtomicU64::new(1);

/// RAII guard for a `0600` temporary rename list file edited in `$EDITOR`.
/// Always removes the file on drop.
#[derive(Debug)]
pub struct EditorRenameFile {
    path: PathBuf,
}

impl EditorRenameFile {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for EditorRenameFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Writes `names` (one per line) to a newly created `0600` temp file in `dir`.
pub fn write_editor_rename_file(dir: &Path, names: &[String]) -> io::Result<EditorRenameFile> {
    fs::create_dir_all(dir)?;
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = EDITOR_RENAME_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("kuro-rename-{pid}-{seq}.txt"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                let mut content = String::new();
                for name in names {
                    content.push_str(name);
                    content.push('\n');
                }
                if let Err(err) = file
                    .write_all(content.as_bytes())
                    .and_then(|()| file.flush())
                {
                    let _ = fs::remove_file(&path);
                    return Err(err);
                }
                return Ok(EditorRenameFile { path });
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to create unique editor rename temp file",
    ))
}

/// Result of applying a batch-rename expression to a set of names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BatchRenamePlan {
    /// `(old_name, new_name)` pairs that actually change.
    pub renames: Vec<(String, String)>,
    /// Names that were left unchanged.
    pub skipped: Vec<String>,
    pub error: Option<String>,
}

/// Plans a batch rename using either a regex substitution
/// (`s/pattern/replacement/`) or a template with `{name}`, `{stem}`, `{ext}`,
/// and `{n}` (1-based counter) placeholders.
pub fn plan_batch_rename(
    names: &[String],
    existing: &HashSet<String>,
    expression: &str,
) -> BatchRenamePlan {
    let expression = expression.trim();
    if names.is_empty() {
        return BatchRenamePlan {
            error: Some("no entries selected".to_string()),
            ..Default::default()
        };
    }
    if expression.is_empty() {
        return BatchRenamePlan::default();
    }

    let substitution = match parse_substitution(expression) {
        Some(Ok(parts)) => Some(parts),
        Some(Err(message)) => {
            return BatchRenamePlan {
                error: Some(message),
                ..Default::default()
            };
        }
        None => None,
    };

    let regex = if let Some((pattern, replacement)) = &substitution {
        match Regex::new(pattern) {
            Ok(regex) => Some((regex, replacement.clone())),
            Err(err) => {
                return BatchRenamePlan {
                    error: Some(format!("invalid regex: {err}")),
                    ..Default::default()
                };
            }
        }
    } else {
        None
    };

    if substitution.is_none()
        && !expression.contains("{name}")
        && !expression.contains("{stem}")
        && !expression.contains("{ext}")
        && !expression.contains("{n}")
    {
        return BatchRenamePlan {
            error: Some(
                "use a template ({name}, {stem}, {ext}, {n}) or s/pattern/replacement/".to_string(),
            ),
            ..Default::default()
        };
    }

    let mut new_names = Vec::with_capacity(names.len());
    for (index, name) in names.iter().enumerate() {
        let new_name = if let Some((regex, replacement)) = &regex {
            regex.replace_all(name, replacement.as_str()).into_owned()
        } else {
            expand_template(expression, name, index + 1)
        };
        new_names.push(new_name);
    }

    validate_rename_targets(names, &new_names, existing, true)
}

/// Plans a bulk rename from the edited text produced by `$EDITOR`.
///
/// Expects one name per line matching `names.len()`. Empty lines, invalid
/// names, duplicate targets, and collisions with non-source entries produce
/// an error. If all names are unchanged, returns an empty `renames` vec with
/// `error: None`.
pub fn plan_editor_rename(
    names: &[String],
    existing: &HashSet<String>,
    edited: &str,
) -> BatchRenamePlan {
    if names.is_empty() {
        return BatchRenamePlan {
            error: Some("no entries selected".to_string()),
            ..Default::default()
        };
    }
    let new_names: Vec<String> = edited.lines().map(str::to_string).collect();
    if new_names.len() != names.len() {
        return BatchRenamePlan {
            error: Some(format!(
                "line count mismatch: expected {}, got {}",
                names.len(),
                new_names.len()
            )),
            ..Default::default()
        };
    }
    validate_rename_targets(names, &new_names, existing, false)
}

fn validate_rename_targets(
    names: &[String],
    new_names: &[String],
    existing: &HashSet<String>,
    error_on_no_change: bool,
) -> BatchRenamePlan {
    let mut plan = BatchRenamePlan::default();
    for new_name in new_names {
        if let Some(error) = validate_name(new_name) {
            plan.error = Some(error);
            return plan;
        }
    }

    // Duplicate targets are always invalid.
    let mut seen: HashMap<&str, &str> = HashMap::new();
    for (old_name, new_name) in names.iter().zip(new_names) {
        if let Some(previous) = seen.insert(new_name.as_str(), old_name.as_str()) {
            plan.error = Some(format!(
                "multiple entries would become '{new_name}' ({previous} and {old_name})"
            ));
            return plan;
        }
    }

    let changed_sources: HashSet<&str> = names
        .iter()
        .zip(new_names)
        .filter(|(old, new)| old != new)
        .map(|(old, _)| old.as_str())
        .collect();
    for (old_name, new_name) in names.iter().zip(new_names) {
        if old_name == new_name {
            plan.skipped.push(old_name.clone());
            continue;
        }
        if existing.contains(new_name) && !changed_sources.contains(new_name.as_str()) {
            plan.error = Some(format!("destination '{new_name}' already exists"));
            return plan;
        }
        plan.renames.push((old_name.clone(), new_name.clone()));
    }
    if error_on_no_change && plan.renames.is_empty() && plan.error.is_none() {
        plan.error = Some("no names would change".to_string());
    }
    plan
}

pub(crate) fn validate_name(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("rename would produce an empty name".to_string());
    }
    if name.contains('\0') {
        return Some("invalid name contains NUL byte".to_string());
    }
    if name.contains('/') {
        return Some(format!("invalid name contains '/': {name}"));
    }
    if name == "." || name == ".." {
        return Some(format!("invalid name: {name}"));
    }
    None
}

fn parse_substitution(expression: &str) -> Option<Result<(String, String), String>> {
    let mut chars = expression.chars();
    if chars.next()? != 's' {
        return None;
    }
    let delimiter = chars.next()?;
    if delimiter.is_alphanumeric() || delimiter.is_whitespace() || delimiter == '\\' {
        return None;
    }
    let rest = chars.as_str();
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            current.push('\\');
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == delimiter {
            parts.push(std::mem::take(&mut current));
            if parts.len() == 2 {
                break;
            }
        } else {
            current.push(ch);
        }
    }
    if escaped {
        current.push('\\');
    }
    if parts.len() < 2 {
        parts.push(current);
    }
    if parts.len() != 2 {
        return Some(Err("expected s/pattern/replacement/".to_string()));
    }
    Some(Ok((parts[0].clone(), parts[1].clone())))
}

fn expand_template(template: &str, name: &str, index: usize) -> String {
    let (stem, ext) = split_name(name);
    let mut out = String::with_capacity(template.len() + name.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push('{');
            rest = after;
            continue;
        };
        let token = &after[..close];
        match token {
            "name" => out.push_str(name),
            "stem" => out.push_str(stem),
            "ext" => out.push_str(ext),
            "n" => out.push_str(&index.to_string()),
            _ => {
                out.push('{');
                out.push_str(token);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

fn split_name(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => (stem, &name[stem.len()..]),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> Vec<String> {
        values
            .iter()
            .map(std::string::ToString::to_string)
            .collect()
    }

    fn existing(values: &[&str]) -> HashSet<String> {
        values
            .iter()
            .map(std::string::ToString::to_string)
            .collect()
    }

    #[test]
    fn numbered_template_renames_with_live_plan() {
        let source = names(&["a.txt", "b.txt", "c.txt"]);
        let existing = existing(&["a.txt", "b.txt", "c.txt"]);
        let plan = plan_batch_rename(&source, &existing, "item_{n}{ext}");
        assert!(plan.error.is_none(), "{:?}", plan.error);
        assert_eq!(
            plan.renames,
            vec![
                ("a.txt".to_string(), "item_1.txt".to_string()),
                ("b.txt".to_string(), "item_2.txt".to_string()),
                ("c.txt".to_string(), "item_3.txt".to_string()),
            ]
        );
    }

    #[test]
    fn regex_substitution_supports_captures() {
        let source = names(&["file1.txt", "file2.txt"]);
        let existing = existing(&["file1.txt", "file2.txt"]);
        let plan = plan_batch_rename(&source, &existing, r"s/file(\d+)/doc_$1/");
        assert!(plan.error.is_none(), "{:?}", plan.error);
        assert_eq!(
            plan.renames,
            vec![
                ("file1.txt".to_string(), "doc_1.txt".to_string()),
                ("file2.txt".to_string(), "doc_2.txt".to_string()),
            ]
        );
    }

    #[test]
    fn detects_duplicate_invalid_and_existing_targets() {
        let source = names(&["a.txt", "b.txt"]);
        let existing = existing(&["a.txt", "b.txt"]);
        let plan = plan_batch_rename(&source, &existing, "same.txt");
        assert!(plan.error.is_some());

        let plan = plan_batch_rename(&source, &existing, "bad/{name}");
        assert!(plan.error.as_deref().unwrap().contains('/'));

        let plan = plan_batch_rename(&source, &existing, "b.txt");
        assert!(plan.error.is_some());

        let plan = plan_batch_rename(&source, &existing, r"s/[/x/");
        assert!(plan.error.unwrap().contains("invalid regex"));
    }

    #[test]
    fn allows_swaps_between_selected_sources_and_skips_unchanged() {
        let source = names(&["a", "b", "c"]);
        let existing = existing(&["a", "b", "c"]);
        let plan = plan_batch_rename(&source, &existing, r"s/^a$/TEMP/");
        assert_eq!(plan.renames, vec![("a".to_string(), "TEMP".to_string())]);
        assert_eq!(plan.skipped, vec!["b".to_string(), "c".to_string()]);

        // Target 'b' exists but b also changes (via a swap-like expression is
        // hard with one regex; verify collision with an unchanged target fails).
        let plan = plan_batch_rename(&source, &existing, r"s/^a$/c/");
        assert!(plan.error.is_some());
    }

    #[test]
    fn template_supports_name_and_stem_placeholders() {
        let source = names(&["photo.jpg", "notes"]);
        let existing = existing(&["photo.jpg", "notes"]);
        let plan = plan_batch_rename(&source, &existing, "{stem}-old{ext}");
        assert!(plan.error.is_none(), "{:?}", plan.error);
        assert_eq!(
            plan.renames,
            vec![
                ("photo.jpg".to_string(), "photo-old.jpg".to_string()),
                ("notes".to_string(), "notes-old".to_string()),
            ]
        );

        let plan = plan_batch_rename(&source, &existing, "{name}.bak");
        assert_eq!(
            plan.renames,
            vec![
                ("photo.jpg".to_string(), "photo.jpg.bak".to_string()),
                ("notes".to_string(), "notes.bak".to_string()),
            ]
        );
    }

    #[test]
    fn editor_rename_handles_swaps_cycles_and_skips_unchanged() {
        let source = names(&["a.txt", "b.txt", "c.txt"]);
        let existing = existing(&["a.txt", "b.txt", "c.txt", "stay.txt"]);

        // 2-way swap + unchanged
        let plan = plan_editor_rename(&source, &existing, "b.txt\na.txt\nc.txt\n");
        assert!(plan.error.is_none(), "{:?}", plan.error);
        assert_eq!(
            plan.renames,
            vec![
                ("a.txt".to_string(), "b.txt".to_string()),
                ("b.txt".to_string(), "a.txt".to_string()),
            ]
        );
        assert_eq!(plan.skipped, vec!["c.txt".to_string()]);

        // 3-way cycle
        let plan = plan_editor_rename(&source, &existing, "b.txt\nc.txt\na.txt\n");
        assert!(plan.error.is_none(), "{:?}", plan.error);
        assert_eq!(plan.renames.len(), 3);

        // Unchanged returns empty renames and no error
        let plan = plan_editor_rename(&source, &existing, "a.txt\nb.txt\nc.txt\n");
        assert!(plan.error.is_none());
        assert!(plan.renames.is_empty());
        assert_eq!(plan.skipped.len(), 3);
    }

    #[test]
    fn editor_rename_rejects_count_mismatch_empty_duplicates_and_invalid_names() {
        let source = names(&["a.txt", "b.txt"]);
        let existing = existing(&["a.txt", "b.txt", "other.txt"]);

        // Line count mismatch (too few / too many)
        let plan = plan_editor_rename(&source, &existing, "a.txt\n");
        assert!(plan.error.unwrap().contains("line count mismatch"));
        let plan = plan_editor_rename(&source, &existing, "a.txt\nb.txt\nc.txt\n");
        assert!(plan.error.unwrap().contains("line count mismatch"));

        // Empty line
        let plan = plan_editor_rename(&source, &existing, "a.txt\n\n");
        assert!(plan.error.unwrap().contains("empty name"));

        // Duplicate target
        let plan = plan_editor_rename(&source, &existing, "same.txt\nsame.txt\n");
        assert!(plan.error.unwrap().contains("multiple entries"));

        // Collision with non-source existing name
        let plan = plan_editor_rename(&source, &existing, "other.txt\nb.txt\n");
        assert!(plan.error.unwrap().contains("already exists"));

        // Invalid names: slash, NUL, dot, dotdot
        assert!(
            plan_editor_rename(&source, &existing, "sub/a.txt\nb.txt\n")
                .error
                .unwrap()
                .contains('/')
        );
        assert!(
            plan_editor_rename(&source, &existing, "a\0.txt\nb.txt\n")
                .error
                .unwrap()
                .contains("NUL")
        );
        assert!(
            plan_editor_rename(&source, &existing, ".\nb.txt\n")
                .error
                .is_some()
        );
        assert!(
            plan_editor_rename(&source, &existing, "..\nb.txt\n")
                .error
                .is_some()
        );
    }

    #[test]
    fn editor_rename_temp_file_is_0600_and_removed_on_drop() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let path = {
            let file =
                write_editor_rename_file(tmp.path(), &names(&["one.txt", "two.txt"])).unwrap();
            let path = file.path().to_path_buf();
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            assert_eq!(fs::read_to_string(&path).unwrap(), "one.txt\ntwo.txt\n");
            path
        };
        assert!(!path.exists(), "temp file must be removed on drop");
    }
}
