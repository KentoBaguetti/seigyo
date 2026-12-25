use std::ops::AddAssign;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TokenUsage {
    pub input: u64,
    pub cached_input: u64,
    pub output: u64,
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, other: Self) {
        self.input += other.input;
        self.cached_input += other.cached_input;
        self.output += other.output;
    }
}

impl TokenUsage {
    /// Subtracts another usage field by field, clamping each field at zero.
    ///
    /// Parameters:
    ///   - other: TokenUsage, the usage to subtract
    ///
    /// Returns:
    ///   - TokenUsage: the per-field difference, never below zero
    fn saturating_sub(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_sub(other.input),
            cached_input: self.cached_input.saturating_sub(other.cached_input),
            output: self.output.saturating_sub(other.output),
        }
    }
}

/// Converts a cumulative token report into the tokens used since the previous report.
/// Codex reports usage cumulative per process, starting from zero in each new process, resumes included.
///
/// Parameters:
///   - run_reported: &mut TokenUsage, the last cumulative report for this process; updated to `reported`
///   - reported: TokenUsage, the latest cumulative report
///
/// Returns:
///   - TokenUsage: the tokens used since the previous report
pub fn new_tokens(run_reported: &mut TokenUsage, reported: TokenUsage) -> TokenUsage {
    let delta = reported.saturating_sub(*run_reported);
    *run_reported = reported;
    delta
}
