use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! define_u32_id {
    ($name:ident) => {
        #[derive(
            Debug,
            Clone,
            Copy,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            Default,
            Serialize,
            Deserialize,
        )]
        #[repr(transparent)]
        pub struct $name(pub u32);

        impl $name {
            pub const INVALID: Self = Self(u32::MAX);

            #[inline]
            pub const fn new(raw: u32) -> Self {
                Self(raw)
            }

            #[inline]
            pub const fn is_valid(self) -> bool {
                self.0 != u32::MAX
            }

            #[inline]
            pub const fn as_usize(self) -> usize {
                self.0 as usize
            }
        }
    };
}

macro_rules! define_u16_id {
    ($name:ident) => {
        #[derive(
            Debug,
            Clone,
            Copy,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            Default,
            Serialize,
            Deserialize,
        )]
        #[repr(transparent)]
        pub struct $name(pub u16);

        impl $name {
            pub const INVALID: Self = Self(u16::MAX);

            #[inline]
            pub const fn new(raw: u16) -> Self {
                Self(raw)
            }

            #[inline]
            pub const fn is_valid(self) -> bool {
                self.0 != u16::MAX
            }

            #[inline]
            pub const fn as_usize(self) -> usize {
                self.0 as usize
            }
        }
    };
}

define_u32_id!(NodeId);
define_u32_id!(EdgeId);
define_u32_id!(BuildingId);
define_u32_id!(WaterId);
define_u32_id!(PoiId);
define_u32_id!(GatewayId);
define_u32_id!(StopId);
define_u32_id!(AgentId);

define_u16_id!(LineId);
define_u16_id!(DepotId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct ScenarioId(pub Uuid);

impl ScenarioId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for ScenarioId {
    fn default() -> Self {
        Self(Uuid::nil())
    }
}
