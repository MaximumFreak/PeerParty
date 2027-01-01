pub use self::emitter::CodeEmitter;
pub use self::thunk::{FixedThunk, UnsafeThunk};

mod emitter;
mod thunk;

/// An interface for generating PIC thunks.
pub trait Thunkable {
  /// Generates the code at the specified address.
  fn generate(&self, address: usize) -> Vec<u8>;

  /// Fallible variant of [`Self::generate`] used during code emission.
  fn try_generate(&self, address: usize) -> crate::error::Result<Vec<u8>> {
    Ok(self.generate(address))
  }

  /// Returns the size of a generated thunk.
  fn len(&self) -> usize;
}

/// Thunkable implementation for static data
impl Thunkable for Vec<u8> {
  /// Generates a static thunk assumed to be PIC
  fn generate(&self, _address: usize) -> Vec<u8> {
    self.clone()
  }

  /// Returns the size of a generated thunk
  fn len(&self) -> usize {
    self.len()
  }
}
