//! X3DH: one side offers signed keys, the other answers, and both arrive at the same secret.

use zeroize::Zeroizing;

use super::keys::{Fingerprint, Identity, KeyPair, Secret, hkdf, verify};
use super::ratchet::{Ratchet, RatchetMessage};
use super::{Error, RandomSource};

/// What an offer publishes. The field names are the wire's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Bundle {
    pub(super) ik: [u8; 32],
    pub(super) sik: [u8; 32],
    pub(super) spk: [u8; 32],
    /// Signs `ik`, `spk` and `opk`, so nobody can keep our signature and swap a key.
    pub(super) sig: [u8; 64],
    pub(super) opk: [u8; 32],
}

/// What an answer carries. The field names are the wire's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Response {
    pub(super) ik: [u8; 32],
    pub(super) sik: [u8; 32],
    pub(super) ek: [u8; 32],
    /// Signs `ik` and `ek`.
    pub(super) sig: [u8; 64],
    /// An empty first message, which proves both sides reached the same secret.
    pub(super) boot: RatchetMessage,
}

impl Bundle {
    pub(super) fn verify(&self) -> Result<Fingerprint, Error> {
        verify(&self.sik, &[&self.ik, &self.spk, &self.opk], &self.sig)?;
        Ok(Fingerprint::of_signing_key(&self.sik))
    }
}

impl Response {
    pub(super) fn verify(&self) -> Result<Fingerprint, Error> {
        verify(&self.sik, &[&self.ik, &self.ek], &self.sig)?;
        Ok(Fingerprint::of_signing_key(&self.sik))
    }
}

/// The private half of an offer, kept until the answer arrives.
pub(super) struct Offer {
    signed: KeyPair,
    one_time: KeyPair,
}

impl Offer {
    pub(super) fn create(identity: &Identity, random: &mut impl RandomSource) -> (Self, Bundle) {
        let signed = KeyPair::generate(random);
        let one_time = KeyPair::generate(random);
        let ik = identity.agreement.public;
        let bundle = Bundle {
            ik,
            sik: identity.signing_public(),
            spk: signed.public,
            sig: identity.sign(&[&ik, &signed.public, &one_time.public]),
            opk: one_time.public,
        };
        (Self { signed, one_time }, bundle)
    }

    /// Open the session an answer describes.
    pub(super) fn complete(
        &self,
        identity: &Identity,
        response: &Response,
        random: &mut impl RandomSource,
    ) -> Result<Ratchet, Error> {
        response.verify()?;
        let secret = shared_secret(&[
            self.signed.agree(&response.ik)?,
            identity.agreement.agree(&response.ek)?,
            self.signed.agree(&response.ek)?,
            self.one_time.agree(&response.ek)?,
        ])?;
        let mut ratchet = Ratchet::for_offering_side(secret, self.signed.clone());
        ratchet.decrypt(&response.boot, random)?;
        Ok(ratchet)
    }
}

/// Answer an offer, and open the session it asks for.
pub(super) fn answer(
    identity: &Identity,
    bundle: &Bundle,
    random: &mut impl RandomSource,
) -> Result<(Response, Ratchet), Error> {
    bundle.verify()?;
    let ephemeral = KeyPair::generate(random);
    let secret = shared_secret(&[
        identity.agreement.agree(&bundle.spk)?,
        ephemeral.agree(&bundle.ik)?,
        ephemeral.agree(&bundle.spk)?,
        ephemeral.agree(&bundle.opk)?,
    ])?;
    let mut ratchet = Ratchet::for_answering_side(&secret, bundle.spk, random)?;
    let ik = identity.agreement.public;
    let response = Response {
        ik,
        sik: identity.signing_public(),
        ek: ephemeral.public,
        sig: identity.sign(&[&ik, &ephemeral.public]),
        boot: ratchet.encrypt(&[])?,
    };
    Ok((response, ratchet))
}

fn shared_secret(agreed: &[Secret; 4]) -> Result<Secret, Error> {
    let mut input = Zeroizing::new([0u8; 128]);
    for (chunk, part) in input.chunks_mut(32).zip(agreed) {
        chunk.copy_from_slice(part.as_slice());
    }
    hkdf(&[0; 32], input.as_slice(), b"obby.world/e2ee x3dh")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::random::Random;

    #[test]
    fn both_sides_arrive_at_one_session() {
        let mut random = Random::seeded([5; 32]);
        let (alice, bob) = (
            Identity::generate(&mut random),
            Identity::generate(&mut random),
        );
        let (offer, bundle) = Offer::create(&alice, &mut random);
        let (response, mut bob_side) = answer(&bob, &bundle, &mut random).expect("answers");
        let mut alice_side = offer
            .complete(&alice, &response, &mut random)
            .expect("completes");
        let message = alice_side.encrypt(b"hi").expect("encrypts");
        assert_eq!(bob_side.decrypt(&message, &mut random), Ok(b"hi".to_vec()));
    }

    #[test]
    fn a_swapped_key_breaks_the_offer_and_the_answer() {
        let mut random = Random::seeded([5; 32]);
        let (alice, bob) = (
            Identity::generate(&mut random),
            Identity::generate(&mut random),
        );
        let (offer, bundle) = Offer::create(&alice, &mut random);
        for swap in [
            |b: &mut Bundle| b.ik = [7; 32],
            |b: &mut Bundle| b.spk = [7; 32],
            |b: &mut Bundle| b.opk = [7; 32],
            |b: &mut Bundle| b.sik = [7; 32],
        ] {
            let mut swapped = bundle.clone();
            swap(&mut swapped);
            assert!(answer(&bob, &swapped, &mut random).is_err());
        }
        let (response, _) = answer(&bob, &bundle, &mut random).expect("answers");
        for swap in [
            |r: &mut Response| r.ik = [7; 32],
            |r: &mut Response| r.ek = [7; 32],
            |r: &mut Response| r.sik = [7; 32],
        ] {
            let mut swapped = response.clone();
            swap(&mut swapped);
            assert!(offer.complete(&alice, &swapped, &mut random).is_err());
        }
    }

    #[test]
    fn an_answer_to_another_offer_does_not_complete_this_one() {
        let mut random = Random::seeded([5; 32]);
        let (alice, bob) = (
            Identity::generate(&mut random),
            Identity::generate(&mut random),
        );
        let (_, first) = Offer::create(&alice, &mut random);
        let (second, _) = Offer::create(&alice, &mut random);
        let (response, _) = answer(&bob, &first, &mut random).expect("answers");
        assert_eq!(
            second.complete(&alice, &response, &mut random).err(),
            Some(Error)
        );
    }
}
