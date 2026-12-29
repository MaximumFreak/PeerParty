/// Error returned while parking or injecting a 32-bit (WOW64) process.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Wow64Error(pub String);
