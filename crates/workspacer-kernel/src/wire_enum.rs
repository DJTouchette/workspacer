//! `wire_enum!`: a closed set of known wire strings plus one fallback variant
//! that carries any other string verbatim.
//!
//! The generated enum serializes as its wire string and deserializes from any
//! string: a known one maps to its variant, anything else (including the empty
//! string) lands in the fallback and serializes back unchanged. That is what
//! lets an older client read a row from a newer engine without failing the
//! whole row, and relay it without corrupting it.
//!
//! The known variants end with a `;`, then comes the fallback (the separator
//! keeps the macro's attribute parsing unambiguous).
//!
//! Build values with `From<&str>`/`From<String>`/`FromStr` or by naming a
//! known variant. Constructing the fallback by hand with a known string (say
//! `Unknown("claude".into())`) makes a value that compares unequal to the
//! known variant; the parsing constructors never do that.

macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $(
                $(#[$vmeta:meta])*
                $variant:ident => $wire:literal,
            )+
            ;
            $(#[$fmeta:meta])*
            $fallback:ident(String),
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $(
                $(#[$vmeta])*
                $variant,
            )+
            $(#[$fmeta])*
            $fallback(String),
        }

        impl $name {
            /// Every known variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The wire string. For the fallback, the string it was read from.
            pub fn as_str(&self) -> &str {
                match self {
                    $($name::$variant => $wire,)+
                    $name::$fallback(other) => other,
                }
            }

            /// The known variant for `wire`, if any. Exact match: the wire is
            /// lowercase and is not trimmed or case-folded here.
            pub fn known(wire: &str) -> Option<Self> {
                match wire {
                    $($wire => Some($name::$variant),)+
                    _ => None,
                }
            }

            /// Parses a wire string; unknown strings land in the fallback.
            pub fn from_wire(wire: &str) -> Self {
                Self::known(wire).unwrap_or_else(|| $name::$fallback(wire.to_owned()))
            }

            /// True unless this is the fallback variant.
            pub fn is_known(&self) -> bool {
                !matches!(self, $name::$fallback(_))
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = ::std::convert::Infallible;

            fn from_str(wire: &str) -> Result<Self, Self::Err> {
                Ok(Self::from_wire(wire))
            }
        }

        impl From<&str> for $name {
            fn from(wire: &str) -> Self {
                Self::from_wire(wire)
            }
        }

        impl From<String> for $name {
            fn from(wire: String) -> Self {
                Self::known(&wire).unwrap_or($name::$fallback(wire))
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                match value {
                    $name::$fallback(other) => other,
                    known => known.as_str().to_owned(),
                }
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Visitor;

                impl ::serde::de::Visitor<'_> for Visitor {
                    type Value = $name;

                    fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        f.write_str(concat!("a ", stringify!($name), " string"))
                    }

                    fn visit_str<E: ::serde::de::Error>(self, wire: &str) -> Result<$name, E> {
                        Ok($name::from_wire(wire))
                    }

                    fn visit_string<E: ::serde::de::Error>(self, wire: String) -> Result<$name, E> {
                        Ok($name::from(wire))
                    }
                }

                deserializer.deserialize_str(Visitor)
            }
        }
    };
}
