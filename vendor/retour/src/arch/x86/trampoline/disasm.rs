//! The underlying disassembler should be opaque to the outside.
use std::slice;

/// Upper bound on bytes read from a single target prologue during disassembly.
const MAX_READ_BYTES: usize = 128;

struct ReadCursor {
  ptr: *const u8,
  remaining: usize,
}

/// A x86/x64 disassembler.
pub struct Disassembler {
  ud: udis::ud,
  _cursor: Box<ReadCursor>,
}

impl Disassembler {
  /// Creates a default x86 disassembler.
  pub fn new(target: *const ()) -> Disassembler {
    let mut cursor = Box::new(ReadCursor {
      ptr: target as *const u8,
      remaining: MAX_READ_BYTES,
    });
    unsafe {
      let mut ud = ::std::mem::zeroed();
      udis::ud_init(&mut ud);
      udis::ud_set_user_opaque_data(&mut ud, cursor.as_mut() as *mut ReadCursor as *mut _);
      udis::ud_set_input_hook(&mut ud, Some(Self::udis_read_address));
      udis::ud_set_mode(&mut ud, (::std::mem::size_of::<usize>() * 8) as u8);
      Disassembler {
        ud,
        _cursor: cursor,
      }
    }
  }

  /// Reads one byte from a pointer and advances it, returning `-1` (EOF) once
  /// the bounded prologue window is exhausted.
  unsafe extern "C" fn udis_read_address(ud: *mut udis::ud) -> libc::c_int {
    let cursor = udis::ud_get_user_opaque_data(ud) as *mut ReadCursor;
    if cursor.is_null() || (*cursor).ptr.is_null() || (*cursor).remaining == 0 {
      return -1;
    }
    let result = *(*cursor).ptr;
    (*cursor).ptr = (*cursor).ptr.add(1);
    (*cursor).remaining -= 1;
    libc::c_int::from(result)
  }
}

/// Safe wrapper around an instruction.
pub struct Instruction {
  address: usize,
  mnemonic: udis::ud_mnemonic_code,
  operands: Vec<udis::ud_operand>,
  bytes: &'static [u8],
}

impl Instruction {
  /// Disassembles a new instruction at the specified address.
  pub unsafe fn new(disasm: &mut Disassembler, address: *const ()) -> Option<Self> {
    let instruction_bytes = udis::ud_disassemble(&mut disasm.ud) as usize;
    if instruction_bytes > 0 {
      Some(Instruction {
        address: address as usize,
        mnemonic: udis::ud_insn_mnemonic(&disasm.ud),
        operands: disasm.ud.operand.to_vec(),
        bytes: slice::from_raw_parts(address as *const _, instruction_bytes),
      })
    } else {
      None
    }
  }

  /// Returns the instruction's address.
  pub fn address(&self) -> usize {
    self.address
  }

  /// Returns the next instruction's address.
  pub fn next_instruction_address(&self) -> usize {
    self.address() + self.len()
  }

  /// Returns the instructions relative branch offset, if applicable.
  pub fn relative_branch_displacement(&self) -> Option<isize> {
    unsafe {
      self
        .operands
        .iter()
        .find(|op| op.otype == udis::ud_type::UD_OP_JIMM)
        .and_then(|op| match op.size {
          8 => Some(op.lval.sbyte as isize),
          32 => Some(op.lval.sdword as isize),
          _ => None,
        })
    }
  }

  /// Returns the instructions RIP operand displacement if applicable.
  pub fn rip_operand_displacement(&self) -> Option<isize> {
    unsafe {
      // The operands displacement (e.g `mov eax, [rip+0x10]` ⟶ 0x10)
      self
        .operands
        .iter()
        .find(|op| op.otype == udis::ud_type::UD_OP_MEM && op.base == udis::ud_type::UD_R_RIP)
        .map(|op| op.lval.sdword as isize)
    }
  }

  /// Returns the byte offset of the RIP operand's disp32 within the instruction.
  ///
  /// PeerParty patch: upstream assumed the displacement is always the last four
  /// bytes, which corrupts instructions with a trailing immediate, e.g.
  /// `cmp dword [rip+disp32], imm8` (83 3D d32 ib). The disp32 directly follows
  /// ModRM, and at most an imm32 can follow it, so it is the one place where the
  /// decoded displacement appears with no more than four bytes after it. Returns
  /// `None` if that place is ambiguous.
  pub fn rip_displacement_offset(&self, displacement: isize) -> Option<usize> {
    let needle = (displacement as i32).to_le_bytes();
    let len = self.bytes.len();
    let mut found = None;
    for index in len.saturating_sub(8)..=len.checked_sub(4)? {
      if self.bytes[index..index + 4] == needle {
        if found.is_some() {
          return None;
        }
        found = Some(index);
      }
    }
    found
  }

  /// Returns true if this instruction any type of a loop.
  pub fn is_loop(&self) -> bool {
    matches!(
      self.mnemonic,
      udis::ud_mnemonic_code::UD_Iloop
        | udis::ud_mnemonic_code::UD_Iloope
        | udis::ud_mnemonic_code::UD_Iloopne
        | udis::ud_mnemonic_code::UD_Ijecxz
        | udis::ud_mnemonic_code::UD_Ijcxz
    )
  }

  /// Returns true if this instruction is an unconditional jump.
  pub fn is_unconditional_jump(&self) -> bool {
    self.mnemonic == udis::ud_mnemonic_code::UD_Ijmp
  }

  /// Returns true if this instruction is a function call.
  pub fn is_call(&self) -> bool {
    self.mnemonic == udis::ud_mnemonic_code::UD_Icall
  }

  /// Returns true if this instruction is a return.
  pub fn is_return(&self) -> bool {
    self.mnemonic == udis::ud_mnemonic_code::UD_Iret
  }

  /// Returns the instruction's bytes.
  pub unsafe fn as_slice(&self) -> &[u8] {
    self.bytes
  }

  /// Returns the size of the instruction in bytes.
  pub fn len(&self) -> usize {
    self.bytes.len()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn insn(bytes: &'static [u8]) -> Instruction {
    Instruction {
      address: 0,
      mnemonic: udis::ud_mnemonic_code::UD_Iinvalid,
      operands: Vec::new(),
      bytes,
    }
  }

  #[test]
  fn rip_displacement_offset_cmp_imm8() {
    // cmp dword [rip + 0x40302010], 0x01 (83 3D d32 ib)
    let inst = insn(&[0x83, 0x3D, 0x10, 0x20, 0x30, 0x40, 0x01]);
    assert_eq!(inst.rip_displacement_offset(0x4030_2010), Some(2));
  }

  #[test]
  fn rip_displacement_offset_mov_imm32() {
    // mov dword [rip + 0x44332211], 0xDDCCBBAA (C7 05 d32 id)
    let inst = insn(&[0xC7, 0x05, 0x11, 0x22, 0x33, 0x44, 0xAA, 0xBB, 0xCC, 0xDD]);
    assert_eq!(inst.rip_displacement_offset(0x4433_2211), Some(2));
  }

  #[test]
  fn rip_displacement_offset_ambiguous_imm32_returns_none() {
    // disp32 bytes identical to trailing imm32 bytes -> ambiguous
    let inst = insn(&[0xC7, 0x05, 0x11, 0x22, 0x33, 0x44, 0x11, 0x22, 0x33, 0x44]);
    assert_eq!(inst.rip_displacement_offset(0x4433_2211), None);
  }

  #[test]
  fn rip_displacement_offset_trailing_and_negative() {
    // mov eax, [rip + 0x01]
    let trailing = insn(&[0x8B, 0x05, 0x01, 0x00, 0x00, 0x00]);
    assert_eq!(trailing.rip_displacement_offset(1), Some(2));
    // cmp dword [rip - 4], 0
    let negative = insn(&[0x83, 0x3D, 0xFC, 0xFF, 0xFF, 0xFF, 0x00]);
    assert_eq!(negative.rip_displacement_offset(-4), Some(2));
  }

  #[test]
  fn rip_displacement_offset_short_or_missing() {
    assert_eq!(insn(&[0x90, 0x90]).rip_displacement_offset(0), None);
    let inst = insn(&[0x83, 0x3D, 0x10, 0x20, 0x30, 0x40, 0x01]);
    assert_eq!(inst.rip_displacement_offset(0x1111_2222), None);
  }
}
