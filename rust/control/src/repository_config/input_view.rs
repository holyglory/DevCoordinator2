//! Read deployment and test ownership from the same bounded configuration bytes.
use super::*;

pub(crate) struct DeploymentInputView {
    pub specification: DeploymentSpec,
    pub application: JsonValue,
    pub tests: Option<JsonValue>,
}

pub(crate) fn deployment_input_view(
    root: &Path,
    bytes: &[u8],
    name: &str,
) -> Result<DeploymentInputView, RepositoryConfigError> {
    let parsed = parse_config(root.to_path_buf(), bytes)?;
    let specification = deployment_from_parsed(&parsed, name)?;
    if parsed.table.contains_key("test") {
        test_inputs_from_parsed(&parsed)?;
    }
    let mut application = parsed.table;
    let tests = application.remove("test");
    Ok(DeploymentInputView {
        specification,
        application: serde_json::to_value(application).map_err(|_| {
            RepositoryConfigError::new("deployment input scope cannot be represented")
        })?,
        tests: tests
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| RepositoryConfigError::new("test input scope cannot be represented"))?,
    })
}
