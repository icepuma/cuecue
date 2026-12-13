//! Layout rules for the Go gc compiler, from go/types/sizes.go and gcsizes.go.

use std::process::Command;

#[derive(Clone, Copy, Debug)]
pub(super) struct Target {
    word_size: u64,
    max_align: u64,
}

impl Target {
    pub(super) fn load() -> Result<Self, String> {
        let output = Command::new("go")
            .args(["env", "GOARCH"])
            .output()
            .map_err(|e| format!("go env GOARCH: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr)
                .trim_end()
                .to_owned());
        }
        Self::for_arch(String::from_utf8_lossy(&output.stdout).trim())
    }

    fn for_arch(arch: &str) -> Result<Self, String> {
        let (word_size, max_align) = match arch {
            "386" | "arm" | "mips" | "mipsle" => (4, 4),
            "amd64p32" => (4, 8),
            "amd64" | "arm64" | "loong64" | "mips64" | "mips64le" | "ppc64" | "ppc64le"
            | "riscv64" | "s390x" | "sparc64" | "wasm" => (8, 8),
            _ => return Err(format!("unsupported Go architecture {arch:?}")),
        };
        Ok(Self {
            word_size,
            max_align,
        })
    }

    pub(super) fn word_bits(self) -> u64 {
        self.word_size * 8
    }

    pub(super) fn word(self) -> Layout {
        Layout {
            size: Some(self.word_size),
            align: self.word_size,
        }
    }

    pub(super) fn basic(self, name: &str) -> Option<Layout> {
        let size = match name {
            "bool" | "byte" | "int8" | "uint8" => 1,
            "int16" | "uint16" => 2,
            "int32" | "uint32" | "rune" | "float32" => 4,
            "int64" | "uint64" | "float64" => 8,
            "int" | "uint" | "uintptr" | "unsafe.Pointer" => return Some(self.word()),
            "string" | "any" | "error" => return Some(self.word().array(2)),
            // Complex numbers align like an array of their two components.
            "complex64" => return Some(self.basic("float32")?.array(2)),
            "complex128" => return Some(self.basic("float64")?.array(2)),
            _ => return None,
        };
        Some(Layout {
            size: Some(size),
            align: size.min(self.max_align),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Layout {
    pub size: Option<u64>,
    pub align: u64,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            size: Some(0),
            align: 1,
        }
    }
}

impl Layout {
    // go/types uses signed 64-bit sizes, even on 32-bit targets. An oversized
    // type still has an alignment and its early field offsets can be valid.
    fn aligned(size: u64, align: u64) -> Option<u64> {
        size.checked_next_multiple_of(align)
            .filter(|&n| i64::try_from(n).is_ok())
    }

    pub(super) fn add_offset(base: Option<u64>, offset: Option<u64>) -> Option<u64> {
        base?
            .checked_add(offset?)
            .filter(|&n| i64::try_from(n).is_ok())
    }

    pub(super) fn array(self, len: u64) -> Self {
        let size = if len == 0 {
            Some(0)
        } else {
            self.size
                .and_then(|n| n.checked_mul(len))
                .filter(|&n| i64::try_from(n).is_ok())
        };
        Self { size, ..self }
    }

    /// The start of a field can fit even when its end overflows.
    pub(super) fn field(&mut self, field: Self) -> Option<u64> {
        self.align = self.align.max(field.align);
        let offset = self.size.and_then(|n| Self::aligned(n, field.align));
        self.size = Self::add_offset(offset, field.size);
        offset
    }

    pub(super) fn finish(self, last_zero: bool) -> Self {
        // A trailing zero-size field in a non-empty allocation must have
        // an address inside the allocation.
        let size = self.size.and_then(|n| {
            let tail = u64::from(last_zero && n != 0);
            Self::aligned(n + tail, self.align)
        });
        Self { size, ..self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_sizes() {
        for (arch, word, wide) in [("386", 4, 4), ("amd64p32", 4, 8), ("wasm", 8, 8)] {
            let t = Target::for_arch(arch).expect("known gc target");
            assert_eq!(
                t.word(),
                Layout {
                    size: Some(word),
                    align: word
                }
            );
            assert_eq!(t.basic("uintptr"), Some(t.word()));
            assert_eq!(t.basic("string"), Some(t.word().array(2)));
            assert_eq!(t.basic("rune"), t.basic("int32"));
            assert_eq!(t.basic("byte"), t.basic("uint8"));
            assert_eq!(
                t.basic("complex64"),
                Some(Layout {
                    size: Some(8),
                    align: 4
                })
            );
            assert_eq!(
                t.basic("complex128"),
                Some(Layout {
                    size: Some(16),
                    align: wide
                })
            );
            assert_eq!(t.basic("unknown"), None);
        }
        assert!(Target::for_arch("unknown").is_err());
    }

    #[test]
    fn struct_offsets_and_padding() {
        let byte = Layout {
            size: Some(1),
            align: 1,
        };
        let word = Layout {
            size: Some(8),
            align: 8,
        };
        let mut s = Layout::default();
        assert_eq!(s.finish(false), s);
        let zero = word.array(0);
        assert_eq!(s.field(zero), Some(0));
        assert_eq!(
            s.finish(true),
            Layout {
                size: Some(0),
                align: 8
            }
        );
        assert_eq!(s.field(byte), Some(0));
        assert_eq!(s.field(word), Some(8));
        assert_eq!(s.field(Layout::default()), Some(16));
        assert_eq!(s.size, Some(16));
        assert_eq!(
            s.finish(true),
            Layout {
                size: Some(24),
                align: 8
            }
        );
        assert_eq!(s.field(byte), Some(16));
        assert_eq!(
            s.finish(false),
            Layout {
                size: Some(24),
                align: 8
            }
        );
    }

    #[test]
    fn oversized_layouts() {
        let byte = Layout {
            size: Some(1),
            align: 1,
        };
        let mut full = byte.array((1 << 63) - 1);
        assert_eq!(byte.array(1 << 63).size, None);
        assert_eq!(full.array(3).size, None);
        assert_eq!(full.array(3).array(0).size, Some(0));
        assert_eq!(full.finish(true).size, None);
        assert_eq!(full.field(byte), Some(i64::MAX as u64));
        assert_eq!(full.size, None);
        assert_eq!(
            full.field(Layout {
                size: Some(0),
                align: 8
            }),
            None
        );
        assert_eq!(full.align, 8);
    }
}
