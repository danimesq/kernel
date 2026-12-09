use core::{fmt, marker::PhantomData};

use crate::Arch;

#[derive(Clone, Copy)]
pub struct PageFlags<A> {
    data: u64,
    arch: PhantomData<A>,
}

impl<A: Arch> PageFlags<A> {
    #[inline(always)]
    pub fn new() -> Self {
        unsafe {
            Self::from_data_u64(
                // Flags set to present, kernel space, read-only, no-execute by default
                A::ENTRY_FLAG_DEFAULT_PAGE_U64
                    | A::ENTRY_FLAG_READONLY_U64
                    | A::ENTRY_FLAG_NO_EXEC_U64
                    | A::ENTRY_FLAG_NO_GLOBAL_U64,
            )
        }
    }

    #[inline(always)]
    pub fn new_table() -> Self {
        unsafe {
            Self::from_data_u64(
                // Flags set to present, kernel space, read-only, no-execute by default
                A::ENTRY_FLAG_DEFAULT_TABLE_U64
                    | A::ENTRY_FLAG_TABLE_NO_EXEC_U64
                    | A::ENTRY_FLAG_TABLE_NO_GLOBAL_U64,
            )
        }
    }

    /// Construct flags using the original pointer-sized API.
    #[inline(always)]
    pub unsafe fn from_data(data: usize) -> Self {
        unsafe { Self::from_data_u64(data as u64) }
    }

    /// Construct flags from the complete 64-bit descriptor value.
    #[inline(always)]
    pub unsafe fn from_data_u64(data: u64) -> Self {
        Self {
            data,
            arch: PhantomData,
        }
    }

    /// Return flags using the original pointer-sized API.
    ///
    /// This panics when high descriptor bits do not fit in `usize`; use
    /// `data_u64` for ARMv7 LPAE flags.
    #[inline(always)]
    pub fn data(&self) -> usize {
        usize::try_from(self.data).expect("flags do not fit in usize; use data_u64()")
    }

    /// Return the complete 64-bit flag value.
    #[inline(always)]
    pub fn data_u64(&self) -> u64 {
        self.data
    }

    /// Set or clear a flag through the original pointer-sized API.
    #[must_use]
    #[inline(always)]
    pub fn custom_flag(self, flag: usize, value: bool) -> Self {
        self.custom_flag_u64(flag as u64, value)
    }

    /// Set or clear a flag in the full 64-bit descriptor.
    #[must_use]
    #[inline(always)]
    pub fn custom_flag_u64(mut self, flag: u64, value: bool) -> Self {
        if value {
            self.data |= flag;
        } else {
            self.data &= !flag;
        }
        self
    }

    #[must_use]
    #[inline(always)]
    pub fn device_memory(self, value: bool) -> Self {
        self.custom_flag_u64(A::ENTRY_FLAG_DEVICE_MEMORY_U64, value)
    }

    #[must_use]
    #[inline(always)]
    pub fn uncacheable(self, value: bool) -> Self {
        self.custom_flag_u64(A::ENTRY_FLAG_UNCACHEABLE_U64, value)
    }

    #[must_use]
    #[inline(always)]
    pub fn write_combining(self, value: bool) -> Self {
        self.custom_flag_u64(A::ENTRY_FLAG_WRITE_COMBINING_U64, value)
    }

    /// Test a flag through the original pointer-sized API.
    #[inline(always)]
    pub fn has_flag(&self, flag: usize) -> bool {
        self.has_flag_u64(flag as u64)
    }

    /// Test a flag in the full 64-bit descriptor.
    #[inline(always)]
    pub fn has_flag_u64(&self, flag: u64) -> bool {
        self.data & flag == flag
    }

    #[inline(always)]
    pub fn has_present(&self) -> bool {
        self.has_flag_u64(A::ENTRY_FLAG_PRESENT_U64)
    }

    #[must_use]
    #[inline(always)]
    pub fn user(self, value: bool) -> Self {
        self.custom_flag_u64(A::ENTRY_FLAG_PAGE_USER_U64, value)
    }

    #[inline(always)]
    pub fn has_user(&self) -> bool {
        self.has_flag_u64(A::ENTRY_FLAG_PAGE_USER_U64)
    }

    #[must_use]
    #[inline(always)]
    pub fn write(self, value: bool) -> Self {
        // Architecture may use readonly or readwrite, or both, support either
        if value {
            self.custom_flag_u64(
                A::ENTRY_FLAG_READONLY_U64 | A::ENTRY_FLAG_READWRITE_U64,
                false,
            )
            .custom_flag_u64(A::ENTRY_FLAG_READWRITE_U64, true)
        } else {
            self.custom_flag_u64(
                A::ENTRY_FLAG_READONLY_U64 | A::ENTRY_FLAG_READWRITE_U64,
                false,
            )
            .custom_flag_u64(A::ENTRY_FLAG_READONLY_U64, true)
        }
    }

    #[inline(always)]
    pub fn has_write(&self) -> bool {
        // Architecture may use readonly or readwrite, or both, support either
        self.data
            & (A::ENTRY_FLAG_READONLY_U64 | A::ENTRY_FLAG_READWRITE_U64)
            == A::ENTRY_FLAG_READWRITE_U64
    }

    #[must_use]
    #[inline(always)]
    pub fn execute(self, value: bool) -> Self {
        // TODO: write xor execute?
        // Architecture may use no exec or exec, support either
        self.custom_flag_u64(A::ENTRY_FLAG_NO_EXEC_U64, !value)
            .custom_flag_u64(A::ENTRY_FLAG_EXEC_U64, value)
    }

    #[inline(always)]
    pub fn has_execute(&self) -> bool {
        // Architecture may use no exec or exec, support either
        self.data & (A::ENTRY_FLAG_NO_EXEC_U64 | A::ENTRY_FLAG_EXEC_U64)
            == A::ENTRY_FLAG_EXEC_U64
    }

    #[must_use]
    #[inline(always)]
    pub fn global(self, value: bool) -> Self {
        // Architecture may use global or non global, support either
        self.custom_flag_u64(A::ENTRY_FLAG_NO_GLOBAL_U64, !value)
            .custom_flag_u64(A::ENTRY_FLAG_GLOBAL_U64, value)
    }

    #[inline(always)]
    pub fn is_global(&self) -> bool {
        self.data & (A::ENTRY_FLAG_GLOBAL_U64 | A::ENTRY_FLAG_NO_GLOBAL_U64)
            == A::ENTRY_FLAG_GLOBAL_U64
    }
}

impl<A: Arch> fmt::Debug for PageFlags<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PageFlags")
            .field("present", &self.has_present())
            .field("write", &self.has_write())
            .field("executable", &self.has_execute())
            .field("user", &self.has_user())
            .field("bits", &format_args!("{:#0x}", self.data))
            .finish()
    }
}
