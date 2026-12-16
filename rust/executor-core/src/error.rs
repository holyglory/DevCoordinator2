use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutorError {
    message: String,
    storage_exhausted: bool,
}

impl ExecutorError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            storage_exhausted: false,
        }
    }

    pub(crate) fn io(operation: &str, error: std::io::Error) -> Self {
        Self {
            message: format!("{operation}: {error}"),
            storage_exhausted: matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)),
        }
    }

    pub fn storage_exhausted(&self) -> bool {
        self.storage_exhausted
    }
}

impl fmt::Display for ExecutorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ExecutorError {}

impl From<std::io::Error> for ExecutorError {
    fn from(error: std::io::Error) -> Self {
        Self::io("executor I/O failed", error)
    }
}

impl From<devcoordinator2_executor_protocol::ContractError> for ExecutorError {
    fn from(error: devcoordinator2_executor_protocol::ContractError) -> Self {
        Self::new(error.to_string())
    }
}
