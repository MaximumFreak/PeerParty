//! Lobbies as the LAN sees them, independent of any SDK. A lobby lives on its owner's
//! copy; everyone else holds the owner's last snapshot. EOS lobbies and sessions and
//! Steam lobbies all map onto this, kept apart by `namespace`.

use crate::id::PeerId;

/// A typed lobby or member attribute value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Boolean attribute value.
    Bool(bool),
    /// 64-bit signed integer attribute value.
    Int(i64),
    /// 64-bit floating-point attribute value.
    Double(f64),
    /// UTF-8 string attribute value.
    Str(String),
}

impl Value {
    fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Double(d) => Some(*d),
            _ => None,
        }
    }

    /// Formats the attribute value as a string.
    pub fn text(&self) -> String {
        match self {
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Double(d) => d.to_string(),
            Value::Str(s) => s.clone(),
        }
    }

    fn text_cow(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Value::Bool(b) => std::borrow::Cow::Owned(b.to_string()),
            Value::Int(i) => std::borrow::Cow::Owned(i.to_string()),
            Value::Double(d) => std::borrow::Cow::Owned(d.to_string()),
            Value::Str(s) => std::borrow::Cow::Borrowed(s.as_str()),
        }
    }
}

/// A key-value attribute attached to a lobby or member.
#[derive(Clone, Debug, PartialEq)]
pub struct Attr {
    /// Attribute key (matched case-insensitively).
    pub key: String,
    /// Attribute value.
    pub value: Value,
    /// Public attributes are visible to searchers; private ones only to members.
    pub public: bool,
}

/// Visibility and join permission level for a lobby.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    /// Anyone may find it with an attribute search.
    Public = 0,
    /// Joinable through presence (a friend's "join game"), not listed in searches.
    Presence = 1,
    /// Joinable only by invitation.
    InviteOnly = 2,
    /// Found and joined like a public one by everyone the player plays with (the LAN,
    /// a room), and closed like the other two to public players, who are strangers:
    /// for an SDK's "friends" lobbies, and for what stands behind a lobby (a party
    /// network).
    Friends = 3,
    /// Found only by those who have it in hand (its id or its exact bucket, a join
    /// code) and then joined like a public one by anyone: for UGS private lobbies, which
    /// anyone with the code may join but no query lists.
    Unlisted = 4,
}

impl Permission {
    /// Whether a stranger (a public player) may find it, by a search it matches, and
    /// join it.
    pub fn open_to_strangers(self) -> bool {
        matches!(self, Permission::Public | Permission::Unlisted)
    }

    /// `None` for a number that is none of these: never taken as `Public`, which would
    /// open to strangers a lobby that was meant to be closed.
    pub fn from_u8(v: u8) -> Option<Permission> {
        Some(match v {
            0 => Permission::Public,
            1 => Permission::Presence,
            2 => Permission::InviteOnly,
            3 => Permission::Friends,
            4 => Permission::Unlisted,
            _ => return None,
        })
    }
}

/// A member currently present in a lobby.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    /// Peer ID of the member.
    pub id: PeerId,
    /// Attributes attached to this member.
    pub attrs: Vec<Attr>,
}

/// Snapshot of a lobby's metadata, attributes, and members.
#[derive(Clone, Debug, PartialEq)]
pub struct Lobby {
    /// Unique lobby identifier.
    pub id: String,
    /// Which front end and kind this is ("eos.lobby", "eos.session", "steam.lobby").
    pub namespace: String,
    /// Peer ID of the current lobby owner.
    pub owner: PeerId,
    /// EOS's bucket id: a partition searches must name. Empty for SDKs without one.
    pub bucket: String,
    /// Maximum number of members allowed in the lobby.
    pub max_members: u32,
    /// Visibility and join permission level.
    pub permission: Permission,
    /// Whether members may invite other peers.
    pub allow_invites: bool,
    /// Whether ownership migrates to another member if the owner leaves.
    pub host_migration: bool,
    /// Whether peers may join this lobby directly by ID.
    pub join_by_id: bool,
    /// Lobby-level attributes.
    pub attrs: Vec<Attr>,
    /// Current lobby members.
    pub members: Vec<Member>,
    /// Its owner's signed claim to it (see `Claim`); none in a lobby a front end made up
    /// to join by id.
    pub claim: Claim,
}

/// Who owns a lobby, signed. Every lobby has a key pair its creator makes; its members
/// hold the secret half (`Msg::State` carries it to them, and only to them), so whoever
/// owns it next can sign, and anyone checks a claim against the public half. A copy
/// that has a lobby's key (from a search, an invite, its own membership) takes word of
/// that lobby only with a claim the key signed: nobody outside it can answer for it or
/// take it over. `term` counts the owners: lower than one already seen is an old claim.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    pub key: [u8; 32],
    pub term: u64,
    pub sig: [u8; 64],
}

impl Default for Claim {
    fn default() -> Claim {
        Claim {
            key: [0; 32],
            term: 0,
            sig: [0; 64],
        }
    }
}

impl std::fmt::Debug for Claim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_none() {
            return f.write_str("Claim(none)");
        }
        write!(
            f,
            "Claim({:02x}{:02x}{:02x}{:02x}.., term {})",
            self.key[0], self.key[1], self.key[2], self.key[3], self.term
        )
    }
}

impl Claim {
    pub fn is_none(&self) -> bool {
        self.key == [0; 32]
    }

    /// `owner`'s claim to lobby `id` for `term`, signed with the lobby's secret.
    pub fn make(secret: &[u8; 32], id: &str, owner: PeerId, term: u64) -> Claim {
        use ed25519_dalek::Signer;
        let sk = ed25519_dalek::SigningKey::from_bytes(secret);
        let key = sk.verifying_key().to_bytes();
        Claim {
            key,
            term,
            sig: sk.sign(&transcript(&key, id, owner, term)).to_bytes(),
        }
    }

    /// Whether this is the lobby key's own word that `owner` owns lobby `id`.
    pub fn holds(&self, id: &str, owner: PeerId) -> bool {
        !self.is_none()
            && ed25519_dalek::VerifyingKey::from_bytes(&self.key).is_ok_and(|vk| {
                vk.verify_strict(
                    &transcript(&self.key, id, owner, self.term),
                    &ed25519_dalek::Signature::from_bytes(&self.sig),
                )
                .is_ok()
            })
    }
}

/// A new lobby's secret key.
pub fn new_lobby_secret() -> [u8; 32] {
    crate::crypto::random_array()
}

/// The public half of a lobby's secret key, as its claims carry it.
pub fn lobby_key(secret: &[u8; 32]) -> [u8; 32] {
    ed25519_dalek::SigningKey::from_bytes(secret)
        .verifying_key()
        .to_bytes()
}

fn transcript(key: &[u8; 32], id: &str, owner: PeerId, term: u64) -> Vec<u8> {
    const PREFIX: &[u8] = b"peerparty lobby owner\0";
    let mut t = Vec::with_capacity(PREFIX.len() + key.len() + 4 + id.len() + owner.0.len() + 8);
    t.extend_from_slice(PREFIX);
    t.extend_from_slice(key);
    t.extend_from_slice(&(id.len() as u32).to_le_bytes());
    t.extend_from_slice(id.as_bytes());
    t.extend_from_slice(&owner.0);
    t.extend_from_slice(&term.to_le_bytes());
    t
}

impl Lobby {
    /// Creates an empty lobby in `namespace` with default settings.
    pub fn new(namespace: &str) -> Lobby {
        Lobby {
            id: String::new(),
            namespace: namespace.into(),
            owner: PeerId::default(),
            bucket: String::new(),
            max_members: 4,
            permission: Permission::Public,
            allow_invites: true,
            host_migration: true,
            join_by_id: false,
            attrs: Vec::new(),
            members: Vec::new(),
            claim: Claim::default(),
        }
    }

    /// Number of remaining open member slots.
    pub fn open_slots(&self) -> u32 {
        self.max_members.saturating_sub(self.members.len() as u32)
    }

    /// Looks up a member by `PeerId`.
    pub fn member(&self, id: PeerId) -> Option<&Member> {
        self.members.iter().find(|m| m.id == id)
    }

    /// Looks up a member mutably by `PeerId`.
    pub fn member_mut(&mut self, id: PeerId) -> Option<&mut Member> {
        self.members.iter_mut().find(|m| m.id == id)
    }

    /// Looks up a lobby attribute by key (case-insensitive).
    pub fn attr(&self, key: &str) -> Option<&Attr> {
        find_attr(&self.attrs, key)
    }

    /// What a searcher outside the lobby is allowed to see.
    pub fn public_view(&self) -> Lobby {
        let mut out = self.clone();
        out.attrs.retain(|a| a.public);
        for m in &mut out.members {
            m.attrs.retain(|a| a.public);
        }
        out
    }
}

/// EOS treats attribute keys case-insensitively, and nothing else relies on case.
pub fn find_attr<'a>(attrs: &'a [Attr], key: &str) -> Option<&'a Attr> {
    attrs.iter().find(|a| a.key.eq_ignore_ascii_case(key))
}

/// Inserts or replaces an attribute by key (case-insensitive).
pub fn set_attr(attrs: &mut Vec<Attr>, attr: Attr) {
    match attrs
        .iter_mut()
        .find(|a| a.key.eq_ignore_ascii_case(&attr.key))
    {
        Some(a) => *a = attr,
        None => attrs.push(attr),
    }
}

/// Removes any attribute matching `key` (case-insensitive); returns whether one was removed.
pub fn remove_attr(attrs: &mut Vec<Attr>, key: &str) -> bool {
    let before = attrs.len();
    attrs.retain(|a| !a.key.eq_ignore_ascii_case(key));
    attrs.len() != before
}

/// Who inherits a lobby whose owner left: the lowest remaining id. Every member applies
/// the same rule to the same roster, so they agree without asking each other.
pub fn elect(members: &[Member], leaving: PeerId) -> Option<PeerId> {
    members
        .iter()
        .map(|m| m.id)
        .filter(|id| *id != leaving)
        .min()
}

/// Comparison operator used in lobby search filters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Equal to.
    Eq,
    /// Not equal to.
    Ne,
    /// Greater than.
    Gt,
    /// Greater than or equal to.
    Ge,
    /// Less than.
    Lt,
    /// Less than or equal to.
    Le,
    /// Sorts by closeness; never excludes.
    Distance,
    /// The value is a `;`-separated list; the attribute must be one of them.
    AnyOf,
    /// Negation of [`Op::AnyOf`].
    NotAnyOf,
    /// The attribute (a string) contains the value.
    Contains,
}

/// A single filter predicate in a lobby search [`Query`].
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// Matches a public lobby attribute by key, operator, and value.
    Attr {
        /// Attribute key to compare.
        key: String,
        /// Comparison operator.
        op: Op,
        /// Value to compare against.
        value: Value,
    },
    /// Matches the lobby bucket string.
    Bucket {
        /// Comparison operator.
        op: Op,
        /// Bucket string to compare against.
        value: String,
    },
    /// Requires at least the given number of current members.
    MinMembers(i64),
    /// Requires at least the given number of open member slots.
    MinSlots(i64),
}

/// Search parameters for discovering lobbies in a namespace.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    /// Lobby namespace to search.
    pub namespace: String,
    /// Optional specific lobby ID to match.
    pub lobby_id: Option<String>,
    /// Optional member whose lobby to match.
    pub member: Option<PeerId>,
    /// Filter predicates that matching lobbies must satisfy.
    pub filters: Vec<Filter>,
    /// Maximum number of lobbies to return.
    pub max_results: u32,
}

impl Query {
    /// Creates an unfiltered query for `namespace` with a default limit of 50 results.
    pub fn new(namespace: &str) -> Query {
        Query {
            namespace: namespace.into(),
            lobby_id: None,
            member: None,
            filters: Vec::new(),
            max_results: 50,
        }
    }
}

pub fn matches(lobby: &Lobby, q: &Query) -> bool {
    if lobby.namespace != q.namespace {
        return false;
    }
    if let Some(id) = &q.lobby_id
        && !lobby.id.eq_ignore_ascii_case(id)
    {
        return false;
    }
    if let Some(member) = q.member
        && lobby.member(member).is_none()
    {
        return false;
    }
    // An open search only finds advertised lobbies. One aimed at an id or a player is
    // looking for that lobby in particular; so is one for an exact bucket (a join code),
    // which finds an unlisted lobby too.
    let aimed = q.lobby_id.is_some() || q.member.is_some();
    let by_code = !lobby.bucket.is_empty()
        && q.filters
            .iter()
            .any(|f| matches!(f, Filter::Bucket { op: Op::Eq, value } if !value.is_empty()));
    let found = match lobby.permission {
        Permission::Public | Permission::Friends => true,
        Permission::Unlisted => aimed || by_code,
        Permission::Presence | Permission::InviteOnly => aimed,
    };
    if !found {
        return false;
    }
    q.filters.iter().all(|f| match f {
        // Buckets double as join codes, which players type in any case.
        Filter::Bucket { op, value } => match *op {
            Op::Eq => lobby.bucket.eq_ignore_ascii_case(value),
            Op::Ne => !lobby.bucket.eq_ignore_ascii_case(value),
            Op::Distance => true,
            _ => compare(
                &Value::Str(lobby.bucket.to_ascii_lowercase()),
                *op,
                &Value::Str(value.to_ascii_lowercase()),
            ),
        },
        Filter::MinMembers(n) => lobby.members.len() as i64 >= *n,
        Filter::MinSlots(n) => lobby.open_slots() as i64 >= *n,
        Filter::Attr { key, op, value } => match lobby.attr(key) {
            Some(a) if a.public => compare(&a.value, *op, value),
            _ => matches!(*op, Op::NotAnyOf | Op::Ne | Op::Distance),
        },
    })
}

fn compare(have: &Value, op: Op, want: &Value) -> bool {
    use std::cmp::Ordering;
    let ord = match (have, want) {
        (Value::Str(a), Value::Str(b)) => Some(a.as_str().cmp(b.as_str())),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
        _ => match (have.as_f64(), want.as_f64()) {
            (Some(a), Some(b)) => a.partial_cmp(&b),
            _ => None,
        },
    };
    match op {
        Op::Eq => ord == Some(Ordering::Equal),
        Op::Ne => ord != Some(Ordering::Equal),
        Op::Gt => ord == Some(Ordering::Greater),
        Op::Ge => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
        Op::Lt => ord == Some(Ordering::Less),
        Op::Le => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
        Op::Distance => true,
        Op::AnyOf => {
            let have_t = have.text_cow();
            want.text_cow().split(';').any(|v| v.trim() == &*have_t)
        }
        Op::NotAnyOf => {
            let have_t = have.text_cow();
            !want.text_cow().split(';').any(|v| v.trim() == &*have_t)
        }
        Op::Contains => have.text_cow().contains(&*want.text_cow()),
    }
}

/// 32 hex digits, the shape EOS uses for lobby ids.
pub fn new_lobby_id() -> String {
    PeerId::random().hex()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lobby() -> Lobby {
        let mut l = Lobby::new("eos.lobby");
        l.id = "abc".into();
        l.bucket = "us:1".into();
        l.max_members = 4;
        l.members.push(Member {
            id: PeerId([1; 16]),
            attrs: vec![],
        });
        l.attrs.push(Attr {
            key: "MODE".into(),
            value: Value::Int(3),
            public: true,
        });
        l.attrs.push(Attr {
            key: "secret".into(),
            value: Value::Str("x".into()),
            public: false,
        });
        l
    }

    #[test]
    fn filters_by_bucket_attributes_and_slots() {
        let l = lobby();
        let mut q = Query::new("eos.lobby");
        q.filters.push(Filter::Bucket {
            op: Op::Eq,
            value: "us:1".into(),
        });
        q.filters.push(Filter::Attr {
            key: "mode".into(),
            op: Op::Ge,
            value: Value::Int(2),
        });
        q.filters.push(Filter::MinSlots(3));
        assert!(matches(&l, &q));
        q.filters.push(Filter::MinSlots(4));
        assert!(!matches(&l, &q));

        let mut other = Query::new("eos.lobby");
        other.filters.push(Filter::Attr {
            key: "mode".into(),
            op: Op::AnyOf,
            value: Value::Str("1;3".into()),
        });
        assert!(matches(&l, &other));
        // Private attributes can't be searched on.
        other.filters = vec![Filter::Attr {
            key: "secret".into(),
            op: Op::Eq,
            value: Value::Str("x".into()),
        }];
        assert!(!matches(&l, &other));
        assert!(!matches(&l, &Query::new("eos.session")));
    }

    #[test]
    fn unlisted_lobbies_only_match_targeted_searches() {
        let mut l = lobby();
        l.permission = Permission::InviteOnly;
        assert!(!matches(&l, &Query::new("eos.lobby")));
        let mut by_id = Query::new("eos.lobby");
        by_id.lobby_id = Some("ABC".into());
        assert!(matches(&l, &by_id));
        // A friends lobby is listed like a public one (who may ask is the engine's part).
        l.permission = Permission::Friends;
        assert!(matches(&l, &Query::new("eos.lobby")));
        for p in [
            Permission::Public,
            Permission::Presence,
            Permission::InviteOnly,
            Permission::Friends,
            Permission::Unlisted,
        ] {
            assert_eq!(Permission::from_u8(p as u8), Some(p));
        }
        assert_eq!(Permission::from_u8(5), None);
        assert_eq!(Permission::from_u8(u8::MAX), None);
    }

    #[test]
    fn election_picks_the_lowest_remaining_id() {
        let m = |b| Member {
            id: PeerId([b; 16]),
            attrs: vec![],
        };
        assert_eq!(
            elect(&[m(5), m(2), m(9)], PeerId([2; 16])),
            Some(PeerId([5; 16]))
        );
        assert_eq!(elect(&[m(2)], PeerId([2; 16])), None);
    }

    #[test]
    fn public_view_hides_private_attributes() {
        let v = lobby().public_view();
        assert!(v.attr("secret").is_none());
        assert!(v.attr("mode").is_some());
    }

    #[test]
    fn an_unlisted_lobby_is_found_by_its_id_or_code_only() {
        let mut l = lobby();
        l.bucket = "ABC123".into();
        l.permission = Permission::Unlisted;
        let open = Query::new(&l.namespace);
        assert!(!matches(&l, &open), "an open search doesn't list it");
        let mut by_code = Query::new(&l.namespace);
        by_code.filters.push(Filter::Bucket {
            op: Op::Eq,
            value: "abc123".into(),
        });
        assert!(matches(&l, &by_code));
        let mut other_code = Query::new(&l.namespace);
        other_code.filters.push(Filter::Bucket {
            op: Op::Ne,
            value: "XYZ".into(),
        });
        assert!(!matches(&l, &other_code), "only an exact code finds it");
        let mut by_id = Query::new(&l.namespace);
        by_id.lobby_id = Some(l.id.clone());
        assert!(matches(&l, &by_id));
        l.permission = Permission::InviteOnly;
        assert!(
            !matches(&l, &by_code),
            "invite-only lobbies stay unfound by bucket"
        );
    }

    #[test]
    fn unlisted_lobby_without_bucket_is_not_found_by_empty_code() {
        let mut l = lobby();
        l.bucket.clear();
        l.permission = Permission::Unlisted;
        let mut empty_code = Query::new(&l.namespace);
        empty_code.filters.push(Filter::Bucket {
            op: Op::Eq,
            value: String::new(),
        });
        assert!(!matches(&l, &empty_code));
        let mut by_id = Query::new(&l.namespace);
        by_id.lobby_id = Some(l.id.clone());
        assert!(matches(&l, &by_id));
    }

    #[test]
    fn large_int_attributes_compare_without_f64_precision_loss() {
        let mut l = lobby();
        let big = (1i64 << 53) + 1;
        set_attr(
            &mut l.attrs,
            Attr {
                key: "BIG".into(),
                value: Value::Int(big),
                public: true,
            },
        );
        let mut eq = Query::new(&l.namespace);
        eq.filters.push(Filter::Attr {
            key: "big".into(),
            op: Op::Eq,
            value: Value::Int(1i64 << 53),
        });
        assert!(!matches(&l, &eq));
        let mut gt = Query::new(&l.namespace);
        gt.filters.push(Filter::Attr {
            key: "big".into(),
            op: Op::Gt,
            value: Value::Int(1i64 << 53),
        });
        assert!(matches(&l, &gt));
    }

    #[test]
    fn distance_filter_never_excludes_missing_or_private_attributes() {
        let l = lobby();
        let mut missing = Query::new(&l.namespace);
        missing.filters.push(Filter::Attr {
            key: "NONEXISTENT".into(),
            op: Op::Distance,
            value: Value::Int(50),
        });
        assert!(matches(&l, &missing));

        let mut private = Query::new(&l.namespace);
        private.filters.push(Filter::Attr {
            key: "secret".into(),
            op: Op::Distance,
            value: Value::Str("y".into()),
        });
        assert!(matches(&l, &private));
    }

    #[test]
    fn any_of_and_not_any_of_handle_whitespace_empty_segments_and_values() {
        let want = Value::Str(" alpha ; ;  beta\t;\n gamma ;".into());
        assert!(compare(&Value::Str("alpha".into()), Op::AnyOf, &want));
        assert!(compare(&Value::Str("beta".into()), Op::AnyOf, &want));
        assert!(compare(&Value::Str("gamma".into()), Op::AnyOf, &want));
        assert!(!compare(&Value::Str("delta".into()), Op::AnyOf, &want));

        assert!(!compare(&Value::Str("alpha".into()), Op::NotAnyOf, &want));
        assert!(compare(&Value::Str("delta".into()), Op::NotAnyOf, &want));

        // Empty segments in want match an empty value.
        assert!(compare(&Value::Str(String::new()), Op::AnyOf, &want));
        assert!(!compare(&Value::Str(String::new()), Op::NotAnyOf, &want));
        assert!(compare(
            &Value::Str(String::new()),
            Op::AnyOf,
            &Value::Str(String::new())
        ));
        assert!(!compare(
            &Value::Str("x".into()),
            Op::AnyOf,
            &Value::Str(String::new())
        ));
        assert!(compare(
            &Value::Str("x".into()),
            Op::NotAnyOf,
            &Value::Str(String::new())
        ));
    }

    #[test]
    fn any_of_and_not_any_of_support_non_string_values() {
        assert!(compare(
            &Value::Int(3),
            Op::AnyOf,
            &Value::Str("1; 2 ; 3".into())
        ));
        assert!(!compare(
            &Value::Int(4),
            Op::AnyOf,
            &Value::Str("1; 2 ; 3".into())
        ));
        assert!(compare(
            &Value::Int(4),
            Op::NotAnyOf,
            &Value::Str("1; 2 ; 3".into())
        ));
        assert!(compare(&Value::Int(3), Op::AnyOf, &Value::Int(3)));
        assert!(!compare(&Value::Int(3), Op::NotAnyOf, &Value::Int(3)));

        assert!(compare(
            &Value::Bool(true),
            Op::AnyOf,
            &Value::Str("false ; true".into())
        ));
        assert!(!compare(&Value::Bool(false), Op::AnyOf, &Value::Bool(true)));
        assert!(compare(
            &Value::Bool(false),
            Op::NotAnyOf,
            &Value::Bool(true)
        ));

        assert!(compare(
            &Value::Double(1.5),
            Op::AnyOf,
            &Value::Str("0.5; 1.5; 2.5".into())
        ));
        assert!(!compare(
            &Value::Double(3.5),
            Op::AnyOf,
            &Value::Str("0.5; 1.5; 2.5".into())
        ));
        assert!(compare(
            &Value::Double(3.5),
            Op::NotAnyOf,
            &Value::Str("0.5; 1.5; 2.5".into())
        ));
    }
}
