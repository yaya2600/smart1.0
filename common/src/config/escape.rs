//! Escaping helpers for embedding arbitrary strings into YAOTL/HCL documents.
//!
//! HCL string literals treat `\` as an escape introducer.  `hcl-edit` parses
//! quoted strings by repeatedly invoking a fragment parser; when a backslash is
//! followed by a byte that is not a recognised escape sequence the fragment
//! parser fails and `build_string` silently swallows that failure, dropping both
//! the backslash *and* the following character.  The practical consequence is
//! that an unescaped Windows path such as `C:\Users\admin\server.crt` is
//! deserialised as `C:sersdminerver.crt`.
//!
//! Any code that interpolates a runtime value into an HCL string literal must
//! run it through [`escape_hcl_string`] first.

/// Escape a value so it can be embedded inside an HCL double-quoted string
/// literal without being mangled by the parser.
///
/// This performs two transformations:
///
/// 1. Every `\` becomes `\\`, which is the only way to represent a literal
///    backslash in HCL.
/// 2. Every `"` becomes `\"` so the value cannot terminate the literal early.
///
/// `${` and `%{` are *not* escaped.  Escaping those would require turning them
/// into `$${` / `%%{`, which the parser unescapes back to `${` / `%{`; however
/// that would also corrupt values that genuinely contain a literal `$${`
/// sequence.  Callers that embed untrusted input containing template markers
/// should reject or sanitise them before interpolation instead.
///
/// # Examples
///
/// ```
/// use red_cell_common::config::escape_hcl_string;
///
/// assert_eq!(escape_hcl_string(r"C:\Users\admin\server.crt"), r"C:\\Users\\admin\\server.crt");
/// assert_eq!(escape_hcl_string("plain"), "plain");
/// ```
#[must_use]
pub fn escape_hcl_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    escaped
}
