//! The underlying disassembler should be opaque to the outside.

/// Upper bound on bytes read from a single target prologue during disassembly.
const MAX_READ_BYTES: usize = 128;

struct ReadCursor {
  target: usize,
  ptr: *const u8,
  remaining: usize,
  buf: [u8; MAX_READ_BYTES],
  read: usize,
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
      target: target as usize,
      ptr: target as *const u8,
      remaining: MAX_READ_BYTES,
      buf: [0u8; MAX_READ_BYTES],
      read: 0,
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
  /// the bounded prologue window is exhausted. Records every read byte into
  /// `cursor.buf` so `Instruction::new` never re-reads live executable memory.
  unsafe extern "C" fn udis_read_address(ud: *mut udis::ud) -> libc::c_int {
    let cursor = udis::ud_get_user_opaque_data(ud) as *mut ReadCursor;
    if cursor.is_null()
      || (*cursor).ptr.is_null()
      || (*cursor).remaining == 0
      || (*cursor).read >= MAX_READ_BYTES
    {
      return -1;
    }
    let result = *(*cursor).ptr;
    (*cursor).buf[(*cursor).read] = result;
    (*cursor).read += 1;
    (*cursor).ptr = (*cursor).ptr.add(1);
    (*cursor).remaining -= 1;
    libc::c_int::from(result)
  }
}

/// Maximum length of an x86/x86-64 instruction in bytes.
const MAX_INSN_LEN: usize = 15;

/// Safe wrapper around an instruction.
pub struct Instruction {
  address: usize,
  mnemonic: udis::ud_mnemonic_code,
  operands: Vec<udis::ud_operand>,
  bytes: [u8; MAX_INSN_LEN],
  len: u8,
}

impl Instruction {
  /// Disassembles a new instruction at the specified address.
  pub unsafe fn new(disasm: &mut Disassembler, address: *const ()) -> Option<Self> {
    let instruction_bytes = udis::ud_disassemble(&mut disasm.ud) as usize;
    if (1..=MAX_INSN_LEN).contains(&instruction_bytes) {
      let offset = (address as usize).checked_sub(disasm._cursor.target)?;
      let end = offset.checked_add(instruction_bytes)?;
      if end > disasm._cursor.read {
        return None;
      }
      let mut bytes = [0u8; MAX_INSN_LEN];
      bytes[..instruction_bytes].copy_from_slice(&disasm._cursor.buf[offset..end]);
      Some(Instruction {
        address: address as usize,
        mnemonic: udis::ud_insn_mnemonic(&disasm.ud),
        operands: disasm.ud.operand.to_vec(),
        bytes,
        len: instruction_bytes as u8,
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
    let bytes = self.as_slice();
    let len = bytes.len();
    let mut found = None;
    for index in len.saturating_sub(8)..=len.checked_sub(4)? {
      if bytes[index..index + 4] == needle {
        if found.is_some() {
          return None;
        }
        found = Some(index);
      }
    }
    found
  }

  /// Returns the x86 condition code (`0x0..=0xF`) for a conditional jump (`Jcc`),
  /// skipping legacy prefixes (and the `0x0F` escape byte for near `Jcc`).
  /// Returns `None` if the instruction is not a recognized `Jcc` encoding.
  pub fn jcc_condition(&self) -> Option<u8> {
    let mut bytes = self.as_slice();
    while let Some((&first, rest)) = bytes.split_first() {
      match first {
        // Legacy prefixes: LOCK, REPNE, REP, segment overrides, operand/address size.
        0xF0 | 0xF2 | 0xF3 | 0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 | 0x66 | 0x67 => {
          bytes = rest;
        }
        // REX prefix (x86-64 only).
        #[cfg(target_arch = "x86_64")]
        0x40..=0x4F => {
          bytes = rest;
        }
        0x0F => match rest.first().copied() {
          Some(op @ 0x80..=0x8F) => return Some(op & 0x0F),
          _ => return None,
        },
        op @ 0x70..=0x7F => return Some(op & 0x0F),
        _ => return None,
      }
    }
    None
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

  /// Returns the instruction's owned bytes.
  pub fn as_slice(&self) -> &[u8] {
    &self.bytes[..self.len as usize]
  }

  /// Returns the size of the instruction in bytes.
  pub fn len(&self) -> usize {
    self.len as usize
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn insn(bytes: &[u8]) -> Instruction {
    assert!(bytes.len() <= MAX_INSN_LEN);
    let mut buf = [0u8; MAX_INSN_LEN];
    buf[..bytes.len()].copy_from_slice(bytes);
    Instruction {
      address: 0,
      mnemonic: udis::ud_mnemonic_code::UD_Iinvalid,
      operands: Vec::new(),
      bytes: buf,
      len: bytes.len() as u8,
    }
  }

  #[test]
  fn owned_instruction_bytes_do_not_alias_source() {
    let mut src = [0x66u8, 0x0F, 0x84, 0x10, 0x00, 0x00, 0x00];
    let inst = insn(&src);
    src.fill(0xCC);
    assert_eq!(
      inst.as_slice(),
      &[0x66, 0x0F, 0x84, 0x10, 0x00, 0x00, 0x00]
    );
    assert_eq!(inst.len(), 7);
  }

  #[test]
  fn jcc_condition_short_and_near_unprefixed() {
    assert_eq!(insn(&[0x74, 0x10]).jcc_condition(), Some(0x4));
    assert_eq!(
      insn(&[0x0F, 0x85, 0x10, 0x00, 0x00, 0x00]).jcc_condition(),
      Some(0x5)
    );
  }

  #[test]
  fn jcc_condition_with_legacy_prefixes() {
    // 66 0F 84 rel32 (operand-size prefix + near JE)
    assert_eq!(
      insn(&[0x66, 0x0F, 0x84, 0x10, 0x00, 0x00, 0x00]).jcc_condition(),
      Some(0x4)
    );
    // 3E 74 rel8 (branch-taken hint + short JE)
    assert_eq!(insn(&[0x3E, 0x74, 0x10]).jcc_condition(), Some(0x4));
    // 2E 0F 85 rel32 (branch-not-taken hint + near JNE)
    assert_eq!(
      insn(&[0x2E, 0x0F, 0x85, 0x10, 0x00, 0x00, 0x00]).jcc_condition(),
      Some(0x5)
    );
    // 66 2E 0F 82 rel32 (multiple legacy prefixes + near JB)
    assert_eq!(
      insn(&[0x66, 0x2E, 0x0F, 0x82, 0x10, 0x00, 0x00, 0x00]).jcc_condition(),
      Some(0x2)
    );
  }

  #[test]
  fn jcc_condition_rejects_non_jcc_and_truncated() {
    assert_eq!(insn(&[]).jcc_condition(), None);
    assert_eq!(insn(&[0x0F]).jcc_condition(), None);
    assert_eq!(insn(&[0x66, 0x90]).jcc_condition(), None);
    assert_eq!(insn(&[0x0F, 0x1F, 0x00]).jcc_condition(), None);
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

  #[test]
  fn disassemble_copies_decoded_bytes_from_cursor_buffer() {
    // Sequence of distinct x86/x86-64 instructions followed by NOP padding.
    let mut code = [0x90u8; MAX_READ_BYTES];
    // nop; push rbp/ebp; ret;
    code[0] = 0x90;
    code[1] = 0x55;
    code[2] = 0xC3;
    let base = code.as_ptr() as *const ();
    let mut disasm = Disassembler::new(base);
    unsafe {
      let i0 = Instruction::new(&mut disasm, base).expect("first instruction");
      assert_eq!(i0.as_slice(), &[0x90]);
      let a1 = (base as usize + i0.len()) as *const ();
      let i1 = Instruction::new(&mut disasm, a1).expect("second instruction");
      assert_eq!(i1.as_slice(), &[0x55]);
      let a2 = (a1 as usize + i1.len()) as *const ();
      let i2 = Instruction::new(&mut disasm, a2).expect("third instruction");
      assert_eq!(i2.as_slice(), &[0xC3]);
    }
  }
}
