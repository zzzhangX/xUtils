use std::io::{self, Write};

use json_syntax::{Parse, Value};
use jsonxf::Formatter;
use rfc9535::{ErrorKind, JsonPath, Limits};
use serde_json::value::RawValue;

pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
pub const MAX_DEPTH: usize = 128;
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_QUERY_BYTES: usize = 4 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Pretty,
    Compact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Indent {
    #[default]
    Two,
    Four,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    pub indent: Indent,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Transform {
    Empty,
    Output(String),
    Matches { output: String, count: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InputLimit,
    OutputLimit,
    Depth(Location),
    Syntax { location: Location, detail: String },
    Formatting,
    QuerySyntax { column: usize, detail: String },
    QueryLimit,
    QueryDocument,
}

impl Error {
    pub fn location(&self) -> Option<Location> {
        match self {
            Self::Depth(location) | Self::Syntax { location, .. } => Some(*location),
            _ => None,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::InputLimit => "输入超过 1 MiB，请分段处理。",
            Self::OutputLimit => "输出超过 4 MiB，请切换到压缩模式或分段处理。",
            Self::Depth(_) => "嵌套超过 128 层，请减少嵌套层数。",
            Self::Syntax { .. } => "JSON 语法错误",
            Self::Formatting => "无法生成结果，请重新处理。",
            Self::QuerySyntax { .. } => "JSONPath 无效",
            Self::QueryLimit => "查询超出处理上限，请缩短路径或缩小匹配范围。",
            Self::QueryDocument => "JSONPath 无法解析此 JSON，请检查字符串转义。",
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Syntax { detail, .. } | Self::QuerySyntax { detail, .. } => Some(detail),
            _ => None,
        }
    }

    pub fn is_input_error(&self) -> bool {
        matches!(
            self,
            Self::InputLimit | Self::Depth(_) | Self::Syntax { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    pub line: usize,
    pub column: usize,
    pub char_index: usize,
}

impl Location {
    fn at(text: &str, offset: usize) -> Self {
        let offset = text.floor_char_boundary(offset.min(text.len()));
        let prefix = &text[..offset];
        let current_line = prefix.rsplit('\n').next().unwrap_or("");
        Self {
            line: prefix.bytes().filter(|byte| *byte == b'\n').count() + 1,
            column: current_line.chars().count() + 1,
            char_index: prefix.chars().count(),
        }
    }

    fn from_serde(text: &str, error: &serde_json::Error) -> Self {
        if error.is_eof() {
            return Self::at(text, text.len());
        }
        // serde_json 的列按 UTF-8 字节计数，egui 光标按 Unicode 字符计数。
        let line_start = text
            .split_inclusive('\n')
            .take(error.line().saturating_sub(1))
            .map(str::len)
            .sum::<usize>();
        Self::at(text, line_start + error.column().saturating_sub(1))
    }
}

pub fn is_empty(text: &str) -> bool {
    text.bytes()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
}

pub fn transform(input: &str, path: &str, options: Options) -> Result<Transform, Error> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Error::InputLimit);
    }
    if is_empty(input) {
        if !path.trim().is_empty() {
            compile_path(path)?;
        }
        return Ok(Transform::Empty);
    }
    if let Some(offset) = excessive_depth(input) {
        return Err(Error::Depth(Location::at(input, offset)));
    }
    // 借用原始值做语法校验，避免构造 Value 时合并重复键或转换数字。
    let raw = serde_json::from_str::<&RawValue>(input).map_err(|error| {
        let detail = error.to_string();
        Error::Syntax {
            location: Location::from_serde(input, &error),
            detail: detail.split(" at line ").next().unwrap_or(&detail).into(),
        }
    })?;
    if path.trim().is_empty() {
        format_text(raw.get().as_bytes(), options).map(Transform::Output)
    } else {
        query(raw.get(), path, options)
    }
}

fn compile_path(path: &str) -> Result<JsonPath, Error> {
    let trimmed = path.trim();
    let limits = Limits::default()
        .with_max_query_length(MAX_QUERY_BYTES)
        .with_max_depth(MAX_DEPTH);
    JsonPath::compile_with(trimmed, limits).map_err(|error| match error.kind() {
        ErrorKind::TooLong | ErrorKind::TooDeep | ErrorKind::TooManyRegexes => Error::QueryLimit,
        _ => {
            let leading = &path[..path.len() - path.trim_start().len()];
            let byte =
                trimmed.floor_char_boundary(error.position().unwrap_or(0).min(trimmed.len()));
            Error::QuerySyntax {
                column: leading.chars().count() + trimmed[..byte].chars().count() + 1,
                detail: error.to_string(),
            }
        }
    })
}

fn query(input: &str, path: &str, options: Options) -> Result<Transform, Error> {
    let path = compile_path(path)?;
    // 先保留数字词法再构建查询树，普通对象键也不会被 serde 的内部数字标记误识别。
    let (document, _) = Value::parse_str(input).map_err(|_| Error::QueryDocument)?;
    let document = document.into_serde_json();
    let matches = path.query(&document).map_err(|_| Error::QueryLimit)?;
    let count = matches.len();
    let mut compact = LimitedOutput(Vec::new());
    serde_json::to_writer(&mut compact, &matches)
        .map_err(|error| output_error(error.io_error_kind()))?;
    let output = match options.mode {
        Mode::Pretty => format_text(&compact.0, options)?,
        Mode::Compact => String::from_utf8(compact.0).map_err(|_| Error::Formatting)?,
    };
    Ok(Transform::Matches { output, count })
}

fn format_text(input: &[u8], options: Options) -> Result<String, Error> {
    let mut formatter = match options.mode {
        Mode::Pretty => Formatter::pretty_printer(),
        Mode::Compact => Formatter::minimizer(),
    };
    if options.mode == Mode::Pretty {
        formatter.indent = match options.indent {
            Indent::Two => "  ".into(),
            Indent::Four => "    ".into(),
        };
    }
    let mut output = LimitedOutput(Vec::new());
    formatter
        .format_buf(input, &mut output)
        .map_err(|error| output_error(Some(error.kind())))?;
    String::from_utf8(output.0).map_err(|_| Error::Formatting)
}

fn output_error(kind: Option<io::ErrorKind>) -> Error {
    match kind {
        Some(io::ErrorKind::FileTooLarge) => Error::OutputLimit,
        _ => Error::Formatting,
    }
}

// 在解析前限制嵌套，字符串里的括号和转义序列不参与统计。
fn excessive_depth(input: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut quoted = false;
    let mut escaped = false;
    for (offset, byte) in input.bytes().enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Some(offset);
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

// 逐次检查格式化写入，避免深层缩进先分配出远大于上限的结果。
struct LimitedOutput(Vec<u8>);

impl Write for LimitedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_OUTPUT_BYTES - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format_only(input: &str, options: Options) -> Result<Transform, Error> {
        transform(input, "", options)
    }

    fn formatted(input: &str, options: Options) -> String {
        let Transform::Output(output) = format_only(input, options).unwrap() else {
            panic!("expected output");
        };
        output
    }

    #[test]
    fn preserves_numbers_keys_escapes_and_unicode_in_both_modes() {
        let input = r#"{ "z": 90071992547409931234567890, "z": 3.0400e+999, "a": "\u4e2d\t \/", "中": -0 }"#;
        assert_eq!(
            formatted(input, Options::default()),
            "{\n  \"z\": 90071992547409931234567890,\n  \"z\": 3.0400e+999,\n  \"a\": \"\\u4e2d\\t \\/\",\n  \"中\": -0\n}"
        );
        assert_eq!(
            formatted(
                input,
                Options {
                    mode: Mode::Compact,
                    ..Default::default()
                }
            ),
            r#"{"z":90071992547409931234567890,"z":3.0400e+999,"a":"\u4e2d\t \/","中":-0}"#
        );
        let four = Options {
            indent: Indent::Four,
            ..Default::default()
        };
        assert_eq!(formatted("[0,{}]", four), "[\n    0,\n    {}\n]");
    }

    #[test]
    fn accepts_scalars_and_handles_empty_input() {
        for input in ["true", "false", "null", "-3", r#""[{}]""#] {
            assert_eq!(
                formatted(&format!(" \t{input}\r\n"), Options::default()),
                input
            );
        }
        assert_eq!(
            format_only(" \t\n\r", Options::default()),
            Ok(Transform::Empty)
        );
    }

    #[test]
    fn rejects_non_json_and_locates_errors_after_multibyte_characters() {
        for input in [
            "// note\n[]",
            "[1,]",
            "true false",
            r#""\x""#,
            "01",
            "\u{a0}",
        ] {
            assert!(
                matches!(
                    format_only(input, Options::default()),
                    Err(Error::Syntax { .. })
                ),
                "{input:?}"
            );
        }
        let input = "{\n  \"中文🙂\": @\n}";
        let error = format_only(input, Options::default()).unwrap_err();
        assert_eq!(
            error.location(),
            Some(Location {
                line: 2,
                column: 10,
                char_index: 11
            })
        );
        let input = "{\"中\":";
        let error = format_only(input, Options::default()).unwrap_err();
        assert_eq!(error.location(), Some(Location::at(input, input.len())));
    }

    #[test]
    fn bounds_input_depth_and_expanded_output() {
        let exact = format!("\"{}\"", "x".repeat(MAX_INPUT_BYTES - 2));
        assert!(format_only(&exact, Options::default()).is_ok());
        assert_eq!(
            format_only(&(exact + " "), Options::default()),
            Err(Error::InputLimit)
        );

        let at_limit = format!("{}0{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(format_only(&at_limit, Options::default()).is_ok());
        let too_deep = format!("[{at_limit}]");
        assert!(matches!(
            format_only(&too_deep, Options::default()),
            Err(Error::Depth(_))
        ));

        let grows = format!(
            "{}{}0{}",
            "[".repeat(64),
            "0,".repeat(35_000),
            "]".repeat(64)
        );
        assert_eq!(
            format_only(&grows, Options::default()),
            Err(Error::OutputLimit)
        );
        assert!(
            format_only(
                &grows,
                Options {
                    mode: Mode::Compact,
                    ..Default::default()
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn jsonpath_selects_fields_wildcards_filters_and_root() {
        let input = r#"{"任务":[{"名称":"格式化","完成":true},{"名称":"校验","完成":false}]}"#;
        for (path, output, count) in [
            ("$.任务[0].名称", r#"["格式化"]"#, 1),
            ("$.任务[*].名称", r#"["格式化","校验"]"#, 2),
            ("$..名称", r#"["格式化","校验"]"#, 2),
            ("$.任务[?@.完成 == true].名称", r#"["格式化"]"#, 1),
            ("$.任务[9]", "[]", 0),
        ] {
            let options = Options {
                mode: Mode::Compact,
                ..Default::default()
            };
            assert_eq!(
                transform(input, path, options),
                Ok(Transform::Matches {
                    output: output.into(),
                    count
                }),
                "{path}"
            );
        }
        assert_eq!(
            transform(
                "null",
                "  $ ",
                Options {
                    indent: Indent::Four,
                    ..Default::default()
                }
            ),
            Ok(Transform::Matches {
                output: "[\n    null\n]".into(),
                count: 1
            })
        );
    }

    #[test]
    fn jsonpath_preserves_large_integers_and_literal_keys() {
        let input = r#"{"ids":[900719925474099312345,2],"$serde_json::private::Number":"普通字段","重复":1,"重复":2}"#;
        let compact = Options {
            mode: Mode::Compact,
            ..Default::default()
        };
        assert_eq!(
            transform(input, "$.ids[*]", compact),
            Ok(Transform::Matches {
                output: "[900719925474099312345,2]".into(),
                count: 2
            })
        );
        assert_eq!(
            transform(input, "$['$serde_json::private::Number','重复']", compact),
            Ok(Transform::Matches {
                output: r#"["普通字段",2]"#.into(),
                count: 2
            })
        );
    }

    #[test]
    fn jsonpath_reports_invalid_paths_and_bounds_copyable_results() {
        let options = Options::default();
        assert!(matches!(
            transform("{}", "  $['中']x", options),
            Err(Error::QuerySyntax { column: 9, .. })
        ));
        assert!(matches!(
            transform("", "$..", options),
            Err(Error::QuerySyntax { .. })
        ));
        assert_eq!(transform("", "$.任务", options), Ok(Transform::Empty));
        assert!(matches!(
            transform("{", "$.任务", options),
            Err(Error::Syntax { .. })
        ));
        let too_long = format!("$['{}']", "a".repeat(MAX_QUERY_BYTES));
        assert_eq!(transform("{}", &too_long, options), Err(Error::QueryLimit));

        let input = format!("[\"{}\"]", "x".repeat(600_000));
        assert_eq!(
            transform(&input, "$[0,0,0,0,0,0,0,0]", options),
            Err(Error::OutputLimit)
        );
    }
}
