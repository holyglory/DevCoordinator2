//! Recognize a single reviewed pytest producer without evaluating Python.
//! A syntactically plausible name alone never selects a tree for retirement.
use super::protected_component;
#[cfg(target_os = "linux")]
use devcoordinator2_executor_protocol::CheckPlan;
#[cfg(any(target_os = "linux", test))]
use tree_sitter::{Node, Parser};

#[cfg(target_os = "linux")]
pub(super) fn suite(check: &CheckPlan) -> Option<&str> {
    let [python, module, pytest, target, rest @ ..] = check.command.as_deref()? else {
        return None;
    };
    if check.cwd != "."
        || python != ".venv/bin/python"
        || module != "-m"
        || pytest != "pytest"
        || check.env.keys().any(|key| {
            matches!(
                key.as_str(),
                "PYTEST_ADDOPTS" | "PYTEST_PLUGINS" | "PYTHONPATH" | "TMPDIR" | "TEMP" | "TMP"
            )
        })
        || !rest.iter().all(|arg| {
            matches!(
                arg.as_str(),
                "-q" | "-v"
                    | "-vv"
                    | "-s"
                    | "-x"
                    | "--quiet"
                    | "--verbose"
                    | "--disable-warnings"
                    | "--tb=short"
                    | "--tb=long"
                    | "--tb=no"
            )
        })
    {
        return None;
    }
    let (suite, _) = target.split_once('/')?;
    if !target.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with(['-', '.'])
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    }) || protected_component(suite)
    {
        return None;
    }
    Some(suite)
}

fn valid_prefix(prefix: &str) -> bool {
    !prefix.starts_with("pytest-of-")
        && !protected_component(prefix)
        && prefix.bytes().any(|c| c.is_ascii_alphanumeric())
        && prefix
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub(super) fn temp_prefix(name: &str) -> Option<&str> {
    // CPython's random component has exactly eight characters. Split at
    // that boundary so similar or overlapping literals cannot match.
    let (prefix, id) = name.split_at_checked(name.len().checked_sub(8)?)?;
    (valid_prefix(prefix)
        && !protected_component(name)
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'))
    .then_some(prefix)
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn matches(name: &str, source: &[u8]) -> bool {
    let Some(prefix) = declared_prefix(source) else {
        return false;
    };
    // pytest's user directory has its own exact account and layout checks.
    name.starts_with("pytest-of-") || temp_prefix(name) == Some(prefix)
}

#[cfg(any(target_os = "linux", test))]
fn declared_prefix(source: &[u8]) -> Option<&str> {
    let src = std::str::from_utf8(source).ok()?;
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(source, None)?;
    if tree.root_node().has_error() || src.contains('\0') {
        return None;
    }
    let mut walk = tree.walk();
    let mut imported = false;
    let mut prefix = None;
    // Inspect the entire syntax tree, including nested declarations. Walk
    // iteratively so input nesting does not grow the daemon's call stack.
    loop {
        let node = walk.node();
        if node.kind() == "wildcard_import" {
            return None;
        }
        if node.kind() == "identifier" {
            match src.get(node.byte_range())? {
                "tempfile" => {
                    let parent = node.parent()?;
                    if parent.kind() == "dotted_name"
                        && parent.named_child_count() == 1
                        && parent.parent()?.kind() == "import_statement"
                        && parent.parent()?.parent()?.kind() == "module"
                        && parent.parent()?.start_position().column == 0
                        && !imported
                    {
                        imported = true;
                    } else if parent.kind() != "attribute"
                        || parent.child_by_field_name("object") != Some(node)
                        || !imported
                        || src.get(parent.child_by_field_name("attribute")?.byte_range())?
                            != "mkdtemp"
                    {
                        // Reject a shadowed or aliased module.
                        return None;
                    }
                }
                "mkdtemp" if imported && prefix.is_none() => {
                    prefix = Some(literal_assignment(node, src)?);
                }
                "mkdtemp" => return None,
                _ => {}
            }
        }
        if walk.goto_first_child() {
            continue;
        }
        while !walk.goto_next_sibling() {
            if !walk.goto_parent() {
                return prefix;
            }
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn literal_assignment<'a>(method: Node<'_>, src: &'a str) -> Option<&'a str> {
    let attr = method.parent()?;
    let call = attr.parent()?;
    let assignment = call.parent()?;
    let statement = assignment.parent()?;
    if attr.kind() != "attribute"
        || src.get(attr.child_by_field_name("object")?.byte_range())? != "tempfile"
        || call.kind() != "call"
        || call.child_by_field_name("function")? != attr
        || assignment.kind() != "assignment"
        || assignment.child_by_field_name("right")? != call
        || assignment.child_by_field_name("left")?.kind() != "identifier"
        || statement.kind() != "expression_statement"
        || statement.start_position().column != 0
        || statement.parent()?.kind() != "module"
    {
        return None;
    }
    let args = call.child_by_field_name("arguments")?;
    let arg = args.named_child(0)?;
    let value = arg.child_by_field_name("value")?;
    if args.kind() != "argument_list"
        || args.named_child_count() != 1
        || arg.kind() != "keyword_argument"
        || src.get(arg.child_by_field_name("name")?.byte_range())? != "prefix"
        || value.kind() != "string"
    {
        return None;
    }
    let literal = src.get(value.byte_range())?;
    let quote = literal.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    let prefix = literal.strip_prefix(quote)?.strip_suffix(quote)?;
    valid_prefix(prefix).then_some(prefix)
}

// The lifecycle fixture needs root process visibility. Exercise the pure
// recognizer, including malformed names, in ordinary unprivileged runs too.
#[test]
fn exact_temporary_name_requires_one_literal_assignment() {
    let source = b"import tempfile\npath = tempfile.mkdtemp(prefix = 'alpha-')\n";
    assert!(matches("alpha-q31x23_t", source));
    for name in [
        "alpha-q31x23_",
        "alpha-q31x23_t2",
        "alpha-q31x23_T",
        ".alpha-q31x23_t",
        "alpha-/q31x23_t",
        "beta-q31x23_t",
        "alpha-q31x23_!",
        "ααλφα-q31x23_t",
    ] {
        assert!(!matches(name, source), "{name}");
    }
    for declaration in [
        "foreign.mkdtemp(prefix='alpha-')",
        "tempfile.mkdtemp(prefix='alpha-' + extra)",
        "tempfile.mkdtemp(prefix='alpha-' 'suffix')",
        "tempfile.mkdtemp(prefix=r'alpha-')",
        "tempfile.mkdtemp(prefix='alpha-.*')",
        "tempfile.mkdtemp(prefix='alpha-', suffix='')",
        "tempfile.mkdtemp(prefix='.private-')",
        "tempfile.mkdtemp(prefix='pytest-of-')",
        "tempfile.mkdtemp(prefix='../alpha-')",
    ] {
        let source = format!("import tempfile\npath = {declaration}\n");
        assert!(
            declared_prefix(source.as_bytes()).is_none(),
            "{declaration}"
        );
    }
}
