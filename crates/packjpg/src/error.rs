use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jpg,
    Pjg,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ErrorTolerance {
    #[default]
    Strict = 1,
    Permissive = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StageId {
    #[default]
    None,
    CheckFile,
    ReadJpeg,
    MergeJpeg,
    DecodeJpeg,
    RecodeJpeg,
    AdaptIcos,
    PredictDc,
    UnpredictDc,
    CheckValueRange,
    CalcZdstLists,
    PackPjg,
    UnpackPjg,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecError {
    OutOfMemory,
    Warning { stage: StageId, message: String },
    Fatal { stage: StageId, message: String },
}

impl CodecError {
    #[inline]
    pub fn fatal(stage: StageId, message: impl Into<String>) -> Self {
        Self::Fatal {
            stage,
            message: message.into(),
        }
    }

    #[inline]
    pub fn warning(stage: StageId, message: impl Into<String>) -> Self {
        Self::Warning {
            stage,
            message: message.into(),
        }
    }

    #[inline]
    pub const fn errorlevel(&self) -> i32 {
        match self {
            Self::Warning { .. } => 1,
            Self::OutOfMemory | Self::Fatal { .. } => 2,
        }
    }

    #[inline]
    pub const fn stage(&self) -> StageId {
        match self {
            Self::OutOfMemory => StageId::None,
            Self::Warning { stage, .. } | Self::Fatal { stage, .. } => *stage,
        }
    }

    #[inline]
    pub fn message(&self) -> &str {
        match self {
            Self::OutOfMemory => "out of memory error",
            Self::Warning { message, .. } | Self::Fatal { message, .. } => message,
        }
    }

    #[inline]
    pub fn with_stage_if_none(self, fallback: StageId) -> Self {
        match self {
            Self::Warning {
                stage: StageId::None,
                message,
            } => Self::Warning {
                stage: fallback,
                message,
            },
            Self::Fatal {
                stage: StageId::None,
                message,
            } => Self::Fatal {
                stage: fallback,
                message,
            },
            other => other,
        }
    }
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CodecError {}

/// Tracks non-fatal warnings (`errorlevel = 1`) within and across pipeline stages,
/// preserving C++ `CodecContext` first-stage / last-message warning semantics.
#[derive(Debug, Default, Clone)]
pub struct WarningState {
    pub message: Option<String>,
    pub stage: StageId,
}

impl WarningState {
    #[inline]
    pub fn record(&mut self, stage: StageId, message: impl Into<String>) {
        self.message = Some(message.into());
        if self.stage == StageId::None {
            self.stage = stage;
        }
    }

    #[inline]
    pub fn record_if_none(&mut self, stage: StageId, message: impl Into<String>) {
        if self.message.is_none() {
            self.record(stage, message);
        }
    }

    #[inline]
    pub const fn has_warning(&self) -> bool {
        self.message.is_some()
    }

    #[inline]
    pub const fn errorlevel(&self) -> i32 {
        if self.message.is_some() {
            1
        } else {
            0
        }
    }

    #[inline]
    pub const fn should_abort(&self, tol: ErrorTolerance) -> bool {
        matches!(tol, ErrorTolerance::Strict) && self.message.is_some()
    }

    pub fn into_error(self) -> CodecError {
        CodecError::Warning {
            stage: self.stage,
            message: self
                .message
                .unwrap_or_else(|| "no errormessage specified".to_string()),
        }
    }
}
