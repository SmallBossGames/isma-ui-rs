//! The LISMA text model (Kotlin `LismaTextModel`): the full source plus the
//! code regions used to map compiler diagnostics to blueprint fragments.

/// A contiguous region of the generated LISMA text belonging to one
/// blueprint fragment. Lines are 1-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeRegion {
    pub name: String,
    pub start_line: i32,
    pub end_line: i32,
}

/// The LISMA source of a project plus the blueprint code regions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LismaTextModel {
    pub full_text: String,
    pub regions: Vec<CodeRegion>,
}

impl LismaTextModel {
    /// The default fragment name (Kotlin `LismaTextModel.DefaultFragment`).
    pub const DEFAULT_FRAGMENT_NAME: &'static str = "Main";

    /// The fragment name covering `line`, or `"Main"` (Kotlin
    /// `fragmentNameByLine`).
    pub fn fragment_name_by_line(&self, line: i32) -> &str {
        self.regions
            .iter()
            .find(|region| region.start_line <= line && line <= region.end_line)
            .map(|region| region.name.as_str())
            .unwrap_or(Self::DEFAULT_FRAGMENT_NAME)
    }
}
