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
            Self::from_data(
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
            Self::from_data(
                // Flags set to present, kernel space, read-only, no-execute by default
                A::ENTRY_FLAG_DEFAULT_TABLE_U64
                    | A::ENTRY_FLAG_TABLE_NO_EXEC_U64
                    | A::ENTRY_FLAG_TABLE_NO_GLOBAL_U64,
            )
        }
    }

    #[inline(always)]
    pub unsafe fn from_data(data: u64) -> Self {
        Self {
            data,
            arch: PhantomData,
        }
    }

    #[inline(always)]
    pub fn data(&self) -> u64 {
        self.data
    }

    #[must_use]
    #[inline(always)]
    pub fn custom_flag(mut self, flag: impl Into<u64>, value: bool) -> Self {
        let flag = flag.into();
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
        self.custom_flag(A::ENTRY_FLAG_DEVICE_MEMORY_U64, value)
    }

    #[must_use]
    #[inline(always)]
    pub fn uncacheable(self, value: bool) -> Self {
        self.custom_flag(A::ENTRY_FLAG_UNCACHEABLE_U64, value)
    }

    #[must_use]
    #[inline(always)]
    pub fn write_combining(self, value: bool) -> Self {
        self.custom_flag(A::ENTRY_FLAG_WRITE_COMBINING_U64, value)
    }

    #[inline(always)]
    pub fn has_flag(&self, flag: impl Into<u64>) -> bool {
        let flag = flag.into();
        self.data & flag == flag
    }

    #[inline(always)]
    pub fn has_present(&self) -> bool {
        self.has_flag(A::ENTRY_FLAG_PRESENT_U64)
    }

    #[must_use]
    #[inline(always)]
    pub fn user(self, value: bool) -> Self {
        self.custom_flag(A::ENTRY_FLAG_PAGE_USER_U64, value)
    }

    #[inline(always)]
    pub fn has_user(&self) -> bool {
        self.has_flag(A::ENTRY_FLAG_PAGE_USER_U64)
    }

    #[must_use]
    #[inline(always)]
    pub fn write(self, value: bool) -> Self {
        // Architecture may use readonly or readwrite, or both, support either
        if value {
            self.custom_flag(
                A::ENTRY_FLAG_READONLY_U64 | A::ENTRY_FLAG_READWRITE_U64,
                false,
            )
            .custom_flag(A::ENTRY_FLAG_READWRITE_U64, true)
        } else {
            self.custom_flag(
                A::ENTRY_FLAG_READONLY_U64 | A::ENTRY_FLAG_READWRITE_U64,
                false,
            )
            .custom_flag(A::ENTRY_FLAG_READONLY_U64, true)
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
        //TODO: write xor execute?
        // Architecture may use no exec or exec, support either
        self.custom_flag(A::ENTRY_FLAG_NO_EXEC_U64, !value)
            .custom_flag(A::ENTRY_FLAG_EXEC_U64, value)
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
        self.custom_flag(A::ENTRY_FLAG_NO_GLOBAL_U64, !value)
            .custom_flag(A::ENTRY_FLAG_GLOBAL_U64, value)
    }

    #[inline(always)]
    pub fn is_global(&self) -> bool {
        // Architecture may use global or non global, support either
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
