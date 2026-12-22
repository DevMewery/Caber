use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// Postcard encodes variant indices. Append new permissions at the end.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub enum Permission {
    Join,
    Subscribe,
    Talk,
    Move,
    KickChannel,
    KickServer,
    Ban,
    Poke,
    FileUpload,
    FileDownload,
    ChannelModify,
    PermissionsModify,
    GrantTalkPower,
}

/// A missing grant denies access, even when both thresholds are zero.
#[derive(Clone, Debug, Eq, PartialEq, Default, Serialize, Deserialize)]
pub struct Permissions {
    power: BTreeMap<Permission, u16>,
    needed_power: BTreeMap<Permission, u16>,
}

impl Permissions {
    pub fn is_threshold_only(&self) -> bool {
        self.power.is_empty()
    }

    pub fn grant(&mut self, permission: Permission, power: u16) {
        self.power.insert(permission, power);
    }

    pub fn revoke(&mut self, permission: Permission) {
        self.power.remove(&permission);
    }

    pub fn power(&self, permission: Permission) -> Option<u16> {
        self.power.get(&permission).copied()
    }

    pub fn set_needed_power(&mut self, permission: Permission, power: u16) {
        if power == 0 {
            self.needed_power.remove(&permission);
        } else {
            self.needed_power.insert(permission, power);
        }
    }

    pub fn needed_power(&self, permission: Permission) -> u16 {
        self.needed_power.get(&permission).copied().unwrap_or(0)
    }

    /// Grants and protections take independent maxima; groups never add power.
    pub fn aggregate<'a>(groups: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut result = Self::default();
        for group in groups {
            for (&permission, &power) in &group.power {
                let current = result.power.entry(permission).or_default();
                *current = (*current).max(power);
            }
            for (&permission, &power) in &group.needed_power {
                result.set_needed_power(permission, result.needed_power(permission).max(power));
            }
        }
        result
    }

    /// Pass `None` only when the action has no corresponding channel or target.
    pub fn allows(
        &self,
        permission: Permission,
        channel: Option<&Self>,
        target: Option<&Self>,
    ) -> bool {
        let channel_min = channel.map_or(0, |p| p.needed_power(permission));
        let target_min = target.map_or(0, |p| p.needed_power(permission));
        self.power(permission)
            .is_some_and(|power| power >= channel_min.max(target_min))
    }

    /// Check an additive grant against the current, trusted channel and target.
    /// Neither authority nor protection may exceed the delegator's own.
    pub fn can_delegate(&self, requested: &Self, channel: Option<&Self>, target: &Self) -> bool {
        self.allows(Permission::PermissionsModify, channel, Some(target))
            && requested
                .power
                .iter()
                .all(|(&key, &value)| self.power(key).is_some_and(|own| value <= own))
            && requested
                .needed_power
                .iter()
                .all(|(&key, &value)| value <= self.needed_power(key))
    }
}

#[cfg(test)]
mod tests {
    use super::{Permission::*, Permissions};

    #[test]
    fn missing_grant_is_distinct_from_explicit_zero() {
        let mut actor = Permissions::aggregate([]);
        actor.set_needed_power(Talk, 10);
        assert!(!actor.allows(Talk, None, None));
        actor.grant(Talk, 0);
        assert!(actor.allows(Talk, None, None));
        assert!(!actor.allows(GrantTalkPower, None, None));
        actor.revoke(Talk);
        assert!(!actor.allows(Talk, None, None));
        assert_eq!(actor.needed_power(Talk), 10);
    }

    #[test]
    fn groups_merge_independent_maxima_in_any_order() {
        let mut a = Permissions::default();
        a.grant(Move, 7);
        a.set_needed_power(Move, 2);
        let mut b = Permissions::default();
        b.grant(Move, 4);
        b.grant(Join, 0);
        b.set_needed_power(Move, 9);
        let merged = Permissions::aggregate([&a, &b]);
        assert_eq!(merged, Permissions::aggregate([&b, &a, &b]));
        assert_eq!(merged.power(Move), Some(7));
        assert_eq!(merged.needed_power(Move), 9);
        assert_eq!(merged.power(Join), Some(0));
        assert_eq!(merged.power(Ban), None);
    }

    #[test]
    fn both_thresholds_are_inclusive_and_action_specific() {
        let mut actor = Permissions::default();
        actor.grant(KickChannel, 5);
        let mut channel = Permissions::default();
        channel.grant(KickServer, u16::MAX);
        channel.set_needed_power(KickChannel, 6);
        let mut target = Permissions::default();
        target.set_needed_power(KickChannel, 5);
        assert!(!actor.allows(KickChannel, Some(&channel), Some(&target)));
        channel.set_needed_power(KickChannel, 5);
        assert!(actor.allows(KickChannel, Some(&channel), Some(&target)));
        assert!(!actor.allows(KickServer, Some(&channel), Some(&target)));
        target.set_needed_power(KickChannel, 6);
        assert!(!actor.allows(KickChannel, Some(&channel), Some(&target)));
    }

    #[test]
    fn delegation_requires_modify_and_respects_existing_protection() {
        let mut actor = Permissions::default();
        actor.grant(Join, 5);
        let mut request = Permissions::default();
        request.grant(Join, 5);
        let mut target = Permissions::default();
        assert!(!actor.can_delegate(&request, None, &target));
        actor.grant(PermissionsModify, 4);
        target.set_needed_power(PermissionsModify, 5);
        assert!(!actor.can_delegate(&request, None, &target));
        target.set_needed_power(PermissionsModify, 4);
        assert!(actor.can_delegate(&request, None, &target));
        let mut channel = Permissions::default();
        channel.set_needed_power(PermissionsModify, 5);
        assert!(!actor.can_delegate(&request, Some(&channel), &target));
    }

    #[test]
    fn delegation_rejects_escalation_in_any_entry() {
        let target = Permissions::default();
        let mut actor = Permissions::default();
        actor.grant(PermissionsModify, 10);
        actor.grant(Talk, 3);
        actor.set_needed_power(Ban, 4);
        let mut request = actor.clone();
        assert!(actor.can_delegate(&request, None, &target));
        request.grant(Ban, 0);
        assert!(!actor.can_delegate(&request, None, &target));
        request.revoke(Ban);
        request.grant(Talk, 4);
        assert!(!actor.can_delegate(&request, None, &target));
        request.grant(Talk, 3);
        request.set_needed_power(Ban, 5);
        assert!(!actor.can_delegate(&request, None, &target));
        request.set_needed_power(Ban, 4);
        request.grant(PermissionsModify, 11);
        assert!(!actor.can_delegate(&request, None, &target));
    }

    #[test]
    fn postcard_preserves_zero_grants_and_protections() {
        let mut source = Permissions::default();
        source.grant(FileUpload, 0);
        source.set_needed_power(FileDownload, u16::MAX);
        let bytes = postcard::to_allocvec(&source).unwrap();
        assert_eq!(postcard::from_bytes::<Permissions>(&bytes).unwrap(), source);
    }
}
