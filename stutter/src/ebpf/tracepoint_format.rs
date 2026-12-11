use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::Context;
use stutter_common::tracepoint_offsets::{TracepointFieldSpec, TracepointName};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TracepointField {
    pub(crate) name: String,
    pub(crate) offset: u32,
    pub(crate) size: u32,
    pub(crate) signed: bool,
    pub(crate) declaration: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TracepointFormat {
    pub(crate) path: PathBuf,
    pub(crate) fields: BTreeMap<String, TracepointField>,
}

pub(crate) fn tracepoint_field_has_offset_and_size(
    format: &TracepointFormat,
    field_name: &str,
    expected_offset: u32,
    min_size: u32,
) -> bool {
    let Some(field) = format.fields.get(field_name) else {
        log::warn!(
            "tracepoint_required_field_missing path={} field={} expected_offset={} required_size={}",
            format.path.display(),
            field_name,
            expected_offset,
            min_size
        );
        return false;
    };

    if field.offset != expected_offset || field.size < min_size {
        log::warn!(
            "tracepoint_required_field_invalid path={} field={} offset={} expected_offset={} size={} required_size={}",
            format.path.display(),
            field.name,
            field.offset,
            expected_offset,
            field.size,
            min_size
        );
        return false;
    }

    true
}

pub(crate) fn validated_tracepoint_field_offset(
    format: &TracepointFormat,
    field_name: &str,
    min_size: u32,
    read_type: &str,
) -> Option<u32> {
    let Some(field) = format.fields.get(field_name) else {
        log::warn!(
            "tracepoint_field_missing path={} field={} read_type={}",
            format.path.display(),
            field_name,
            read_type
        );
        return None;
    };

    if field.size < min_size {
        log::warn!(
            "tracepoint_field_too_small path={} field={} offset={} size={} required_size={} read_type={}",
            format.path.display(),
            field.name,
            field.offset,
            field.size,
            min_size,
            read_type
        );
        return None;
    }

    Some(field.offset)
}

/// Where `sched_stat_wait` keeps the two fields the probe reads. The task name in front of them
/// changed representation between kernels, so the offsets come from the running kernel's format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StatWaitOffsets {
    pub(crate) pid_offset: u32,
    pub(crate) delay_offset: u32,
}

pub(crate) fn stat_wait_offsets(format: &str) -> anyhow::Result<StatWaitOffsets> {
    let format = parse_tracepoint_format(PathBuf::from("sched_stat_wait"), format);
    let offset = |name: &str, size: u32| {
        let field = format
            .fields
            .get(name)
            .with_context(|| format!("sched_stat_wait has no field `{name}`"))?;
        anyhow::ensure!(
            field.size == size && field.offset != 0,
            "sched_stat_wait field `{name}` has offset {} and size {}, expected size {size}",
            field.offset,
            field.size
        );
        Ok(field.offset)
    };
    Ok(StatWaitOffsets {
        pid_offset: offset("pid", 4)?,
        delay_offset: offset("delay", 8)?,
    })
}

pub(crate) fn stat_wait_offsets_at(path: &Path) -> anyhow::Result<StatWaitOffsets> {
    let format = fs::read_to_string(path)
        .with_context(|| format!("failed to read tracepoint format {}", path.display()))?;
    stat_wait_offsets(&format).with_context(|| path.display().to_string())
}

pub(crate) fn parse_tracepoint_format_at(path: &Path) -> anyhow::Result<TracepointFormat> {
    let contents = fs::read_to_string(path)
        .with_context(|| format!("failed to read tracepoint format {}", path.display()))?;
    Ok(parse_tracepoint_format(path.to_path_buf(), &contents))
}

pub(crate) fn parse_tracepoint_format(path: PathBuf, contents: &str) -> TracepointFormat {
    let fields = contents
        .lines()
        .filter_map(parse_tracepoint_field_line)
        .map(|field| (field.name.clone(), field))
        .collect();

    TracepointFormat { path, fields }
}

fn parse_tracepoint_field_line(line: &str) -> Option<TracepointField> {
    let mut name = None;
    let mut offset = None;
    let mut size = None;
    let mut signed = None;

    for part in line.split(';') {
        let part = part.trim();
        if let Some(declaration) = part.strip_prefix("field:") {
            name = parse_tracepoint_field_name(declaration);
        } else if let Some(value) = part.strip_prefix("offset:") {
            offset = value.trim().parse::<u32>().ok();
        } else if let Some(value) = part.strip_prefix("size:") {
            size = value.trim().parse::<u32>().ok();
        } else if let Some(value) = part.strip_prefix("signed:") {
            signed = Some(value.trim() != "0");
        }
    }

    Some(TracepointField {
        name: name?,
        offset: offset?,
        size: size?,
        signed: signed.unwrap_or(false),
        declaration: line.trim().to_owned(),
    })
}

fn parse_tracepoint_field_name(declaration: &str) -> Option<String> {
    let token = declaration.split_whitespace().last()?;
    let token = token.trim_start_matches('*');
    let token = token.split('[').next().unwrap_or(token);
    let token = token.trim();

    if token.is_empty() {
        None
    } else {
        Some(token.to_owned())
    }
}

pub(crate) fn validate_optional_tracepoint_format_at(
    path: &Path,
    name: TracepointName<'_>,
    expected_offsets: &[TracepointFieldSpec],
    warn_on_missing: bool,
) -> anyhow::Result<bool> {
    if !path.exists() {
        if warn_on_missing {
            log::warn!(
                "optional tracepoint format missing: {}; continuing without {name}",
                path.display(),
                name = name.as_str()
            );
        }
        return Ok(false);
    }

    // A present but incompatible optional tracepoint is unavailable coverage, never a startup
    // failure: attaching it with the wrong offsets would read the wrong field.
    if let Err(error) = validate_tracepoint_format_at_named(path, name, expected_offsets) {
        log::warn!(
            "optional tracepoint {} has an incompatible layout; continuing without it (degraded coverage): {error:#}",
            name.as_str()
        );
        return Ok(false);
    }
    Ok(true)
}

pub(crate) fn validate_tracepoint_format_at(
    path: &Path,
    expected_offsets: &[TracepointFieldSpec],
) -> anyhow::Result<()> {
    let tracepoint_name = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .unwrap_or("tracepoint");

    validate_tracepoint_format_at_named(
        path,
        TracepointName::new(tracepoint_name),
        expected_offsets,
    )
}

pub(crate) fn validate_tracepoint_format_at_named(
    path: &Path,
    tracepoint_name: TracepointName<'_>,
    expected_offsets: &[TracepointFieldSpec],
) -> anyhow::Result<()> {
    let format = fs::read_to_string(path)
        .with_context(|| format!("failed to read tracepoint format {}", path.display()))?;

    validate_tracepoint_format_named(tracepoint_name, &format, expected_offsets).with_context(
        || {
            format!(
                "{tracepoint_name} tracepoint format {} did not match the eBPF program assumptions",
                path.display(),
                tracepoint_name = tracepoint_name.as_str(),
            )
        },
    )
}

#[cfg(test)]
pub(crate) fn validate_tracepoint_format(
    format: &str,
    expected_offsets: &[TracepointFieldSpec],
) -> anyhow::Result<()> {
    validate_tracepoint_format_named(TracepointName::new("tracepoint"), format, expected_offsets)
}

pub(crate) fn validate_tracepoint_format_named(
    tracepoint_name: TracepointName<'_>,
    format_content: &str,
    expected_offsets: &[TracepointFieldSpec],
) -> anyhow::Result<()> {
    let tracepoint_name_str = tracepoint_name.as_str();
    let format = parse_tracepoint_format(PathBuf::from(tracepoint_name_str), format_content);
    let fields = &format.fields;

    for field_spec in expected_offsets {
        let field_name = field_spec.name.as_str();
        let expected_offset = field_spec.offset;
        let Some(field) = fields.get(field_name) else {
            return Err(tracepoint_missing_field_error(
                tracepoint_name,
                field_name,
                fields,
            ));
        };

        if field.offset as usize != expected_offset {
            return Err(tracepoint_offset_mismatch_error(
                tracepoint_name,
                field_name,
                expected_offset,
                field,
            ));
        }
        if field_spec.size != 0 && field.size as usize != field_spec.size {
            anyhow::bail!(
                "{tracepoint_name_str} tracepoint field `{field_name}` is {} bytes wide but the reader assumes {}: `{}`",
                field.size,
                field_spec.size,
                field.declaration
            );
        }
        if let Some(signed) = field_spec.signed
            && field.size != 0
            && field.signed != signed
            && field_spec.size != 0
        {
            anyhow::bail!(
                "{tracepoint_name_str} tracepoint field `{field_name}` signedness differs from the reader's assumption (signed={signed}): `{}`",
                field.declaration
            );
        }
    }

    Ok(())
}

fn tracepoint_offset_mismatch_error(
    tracepoint_name: TracepointName<'_>,
    field_name: &str,
    expected: usize,
    field: &TracepointField,
) -> anyhow::Error {
    let tracepoint_name = tracepoint_name.as_str();
    anyhow::anyhow!(
        "{} tracepoint layout mismatch for field `{}`: expected offset {}, got {}. Parsed declaration: `{}`{}",
        tracepoint_name,
        field_name,
        expected,
        field.offset,
        field.declaration,
        tracepoint_layout_hint(tracepoint_name, field_name),
    )
}

fn tracepoint_missing_field_error(
    tracepoint_name: TracepointName<'_>,
    field_name: &str,
    fields: &BTreeMap<String, TracepointField>,
) -> anyhow::Error {
    let tracepoint_name = tracepoint_name.as_str();
    let available = fields.keys().cloned().collect::<Vec<_>>().join(", ");

    anyhow::anyhow!(
        "{} tracepoint missing expected field `{}`. Available parsed fields: [{}].{}",
        tracepoint_name,
        field_name,
        available,
        tracepoint_layout_hint(tracepoint_name, field_name),
    )
}

fn tracepoint_layout_hint(tracepoint_name: &str, field_name: &str) -> &'static str {
    if tracepoint_name == "sched_switch"
        && matches!(
            field_name,
            "prev_state" | "next_comm" | "next_pid" | "next_prio"
        )
    {
        " Hint: `sched_switch` layout differs from stutter's eBPF read offsets. A common cause is a different `prev_state` field type/size, which shifts later fields such as `next_comm`, `next_pid`, and `next_prio`. stutter rejects this layout to avoid reading the wrong tracepoint bytes."
    } else {
        " Hint: the running kernel tracepoint format does not match stutter's compiled eBPF read offsets. stutter rejects this layout to avoid mis-decoding tracepoint data."
    }
}
