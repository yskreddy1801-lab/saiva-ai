use serde::{Deserialize, Serialize};

/// Five execution modes. Dry-run is the CLI default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    DryRun,
    Background,
    Drive,
    Guide,
    ConfirmAll,
}

impl ExecutionMode {
    pub fn posts_input(self) -> bool {
        matches!(self, Self::Background | Self::Drive | Self::ConfirmAll)
    }

    pub fn uses_pointer(self) -> bool {
        matches!(self, Self::Drive | Self::ConfirmAll)
    }

    pub fn requires_confirm_for_every_act(self) -> bool {
        matches!(self, Self::ConfirmAll)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::Background => "background",
            Self::Drive => "drive",
            Self::Guide => "guide",
            Self::ConfirmAll => "confirm_all",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "dry_run" | "dryrun" => Some(Self::DryRun),
            "background" => Some(Self::Background),
            "drive" => Some(Self::Drive),
            "guide" => Some(Self::Guide),
            "confirm_all" | "confirmall" => Some(Self::ConfirmAll),
            _ => None,
        }
    }
}
