//! Who a node is: [`NodeId`], the key its TLS certificate carries and it
//! proves to its relay, and [`NodeKey`], the node's own keys.
//!
//! One key names a node on every way to it: a dial, direct or through the
//! relay, expects a certificate whose public key is the id, so the
//! [`NodeId::fingerprint`] a dialer pins is fixed by the id alone.
//!
//! A node's key is a hybrid one (Ed448 + ML-DSA-44, and X448 to seal to
//! it; `hybrid`), its id the SHA-256 of its public key. Nodes created
//! before it were Ed25519 keys, their ids the public key itself: until the
//! legacy cutoff ([`crate::LEGACY_UNTIL`]) such a node keeps its Ed25519 key
//! beside its new hybrid one, to serve peers that still dial the old id and
//! to vouch for the new one (an alias), so they learn it.

use std::{fmt, str::FromStr, sync::Arc};
#[cfg(feature = "server")]
use std::{io, path::Path};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest as _, Sha256};
use stencil_encoding::{
	base32,
	base64::{Engine as _, STANDARD_NO_PAD},
	hex,
};
use stencil_i18n::tr;

use crate::hybrid::HybridKey;

/// The DER of an Ed25519 `SubjectPublicKeyInfo` up to its 32-byte key
/// (RFC 8410): what a certificate's public key hashes over.
pub const ED25519_SPKI: [u8; 12] =
	[0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

/// A node: the key it proves.
///
/// Every connection a node runtime hands out names its peer by a `NodeId`
/// the TLS handshake proved. Membership, grants and pins are sets of ids.
///
/// Two kinds ([`NodeIdKind`]): a hybrid key's id is the SHA-256 of its
/// `SubjectPublicKeyInfo` (every node's since the hybrid keys); a legacy
/// node's is its Ed25519 public key, accepted until the cutoff
/// ([`crate::LEGACY_UNTIL`]).
///
/// Text: [`Display`](fmt::Display) writes lowercase hex, 64 digits for an
/// Ed25519 id and 66 for a hybrid one (its tag `01`, then the digest);
/// [`FromStr`] (and [`NodeId::parse`]) also reads them in upper case and
/// reads the base32 forms ([`NodeId::to_base32`], 52 and 53 characters).
///
/// Serde: the hex text in human-readable formats (JSON, TOML); in binary
/// ones (postcard, CBOR, bincode) a byte string, the 32 bytes of an Ed25519
/// id or the 33 of a hybrid one's tag and digest. Text is checked (an
/// Ed25519 id is a curve point); bytes are taken as they are, since a
/// binary record comes from a node that already holds the id.
///
/// The bytes are public so that ids can be made and compared freely (a
/// simulation's `NodeId::Hybrid([1; 32])`); no handshake ever proves such
/// an id.
///
/// # Example
/// ```
/// use stencil_net::NodeId;
///
/// let hex = format!("58{}", "66".repeat(31));
/// let id: NodeId = hex.parse()?;
/// assert_eq!(id.to_string(), hex);
/// assert_eq!(id.short(), "5866666666");
/// assert_eq!(NodeId::parse(&id.to_base32())?, id);
///
/// let hybrid = NodeId::Hybrid([0xab; 32]);
/// assert_eq!(hybrid.to_string(), format!("01{}", "ab".repeat(32)));
/// assert_eq!(NodeId::parse(&hybrid.to_base32())?, hybrid);
/// # Ok::<(), stencil_net::ParseNodeIdError>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeId {
	/// A legacy node: its Ed25519 public key.
	Ed25519([u8; 32]),
	/// A hybrid key's node: the SHA-256 of its `SubjectPublicKeyInfo`.
	Hybrid([u8; 32]),
}

/// Which kind of key a [`NodeId`] names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeIdKind {
	/// An Ed25519 key ([`NodeId::Ed25519`]); wire tag `0x00`.
	Ed25519,
	/// A hybrid key ([`NodeId::Hybrid`]); wire tag `0x01`.
	Hybrid,
}

impl NodeIdKind {
	/// The kind's tag byte on the wire ([`NodeId::to_wire`]).
	pub const fn tag(self) -> u8 {
		match self {
			Self::Ed25519 => 0x00,
			Self::Hybrid => 0x01,
		}
	}
}

impl NodeId {
	/// The id `text` names: an Ed25519 id's 64 hex digits or 52 base32
	/// characters, checked to be a public key, or a hybrid id's 66 hex
	/// digits or 53 base32 characters, starting with its tag `0x01` (either
	/// case, no padding).
	///
	/// # Errors
	/// [`ParseNodeIdError::Malformed`] when `text` is none of those forms;
	/// [`ParseNodeIdError::NotAKey`] when an Ed25519 id's 32 bytes are no
	/// point on the curve (a typo in an id usually is not one).
	pub fn parse(text: &str) -> Result<Self, ParseNodeIdError> {
		let text = text.as_bytes();
		if let Some(bytes) = hex::decode_array::<32>(text).or_else(|| base32::decode_array(text)) {
			ed25519_dalek::VerifyingKey::from_bytes(&bytes).map_err(ParseNodeIdError::NotAKey)?;
			return Ok(Self::Ed25519(bytes));
		}
		hex::decode_array::<33>(text)
			.or_else(|| base32::decode_array(text))
			.and_then(|wire| Self::from_wire(&wire))
			.filter(|id| id.kind() == NodeIdKind::Hybrid)
			.ok_or(ParseNodeIdError::Malformed)
	}

	/// Which kind of key it names.
	pub const fn kind(&self) -> NodeIdKind {
		match self {
			Self::Ed25519(_) => NodeIdKind::Ed25519,
			Self::Hybrid(_) => NodeIdKind::Hybrid,
		}
	}

	/// Its 32 bytes: the Ed25519 key, or the hybrid key's digest.
	pub const fn as_bytes(&self) -> &[u8; 32] {
		match self {
			Self::Ed25519(bytes) | Self::Hybrid(bytes) => bytes,
		}
	}

	/// The 33 bytes the relay protocol (v4) names it by: its kind's tag,
	/// then its 32 bytes.
	pub fn to_wire(&self) -> [u8; 33] {
		let mut out = [0; 33];
		out[0] = self.kind().tag();
		out[1..].copy_from_slice(self.as_bytes());
		out
	}

	/// The id 33 wire bytes name ([`NodeId::to_wire`]); `None` for an
	/// unknown tag. The bytes are taken as they are.
	pub fn from_wire(wire: &[u8; 33]) -> Option<Self> {
		let (&tag, bytes) = wire.split_first()?;
		let bytes = *bytes.as_array()?;
		match tag {
			0x00 => Some(Self::Ed25519(bytes)),
			0x01 => Some(Self::Hybrid(bytes)),
			_ => None,
		}
	}

	/// `SHA256:<base64>` of the id's `SubjectPublicKeyInfo`: what the node's
	/// TLS certificate hashes to, so what a dialer pins for it and
	/// `known_hosts`-style files store. A hybrid id is that digest already.
	pub fn fingerprint(&self) -> String {
		let digest: [u8; 32] = match self {
			Self::Ed25519(key) => Sha256::new()
				.chain_update(ED25519_SPKI)
				.chain_update(key)
				.finalize()
				.into(),
			Self::Hybrid(digest) => *digest,
		};
		format!("SHA256:{}", STANDARD_NO_PAD.encode(digest))
	}

	/// The first ten hex digits of its 32 bytes, to name the node in logs
	/// and messages.
	pub fn short(&self) -> String {
		let mut out = String::with_capacity(10);
		hex::encode_into(&self.as_bytes()[..5], &mut out);
		out
	}

	/// The lowercase base32 form (52 characters for an Ed25519 id, 53 for
	/// a hybrid one's tag and digest): shorter than hex, for QR codes and
	/// links.
	pub fn to_base32(&self) -> String {
		match self {
			Self::Ed25519(key) => base32::encode(key),
			Self::Hybrid(_) => base32::encode(&self.to_wire()),
		}
	}

	/// Whether the id may name a node: an Ed25519 id's 32 bytes are a public
	/// key (a point on the curve), what [`NodeId::parse`] checks, for ids
	/// that arrive as bytes (a host spec's, a pairing link's); any digest
	/// may be a hybrid key's.
	pub fn is_valid(&self) -> bool {
		match self {
			Self::Ed25519(key) => ed25519_dalek::VerifyingKey::from_bytes(key).is_ok(),
			Self::Hybrid(_) => true,
		}
	}

	/// The node a hybrid key's master `seed` is: for fixtures and
	/// screenshots that need a fixed, valid id without a key file.
	pub fn from_seed(seed: &[u8; 32]) -> Self {
		HybridKey::from_seed(seed).id()
	}

	/// The legacy node an Ed25519 `seed` is (its public key): for fixtures
	/// of nodes from before the hybrid keys.
	pub fn legacy_from_seed(seed: &[u8; 32]) -> Self {
		Self::Ed25519(
			ed25519_dalek::SigningKey::from_bytes(seed)
				.verifying_key()
				.to_bytes(),
		)
	}
}

impl fmt::Display for NodeId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if let Self::Hybrid(_) = self {
			write!(f, "{:02x}", self.kind().tag())?;
		}
		for byte in self.as_bytes() {
			write!(f, "{byte:02x}")?;
		}
		Ok(())
	}
}

impl fmt::Debug for NodeId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "NodeId({self})")
	}
}

impl FromStr for NodeId {
	type Err = ParseNodeIdError;

	fn from_str(text: &str) -> Result<Self, Self::Err> {
		Self::parse(text)
	}
}

impl Serialize for NodeId {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		if serializer.is_human_readable() {
			serializer.collect_str(self)
		} else {
			match self {
				Self::Ed25519(key) => serializer.serialize_bytes(key),
				Self::Hybrid(_) => serializer.serialize_bytes(&self.to_wire()),
			}
		}
	}
}

impl<'de> Deserialize<'de> for NodeId {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		if deserializer.is_human_readable() {
			deserializer.deserialize_str(IdVisitor)
		} else {
			deserializer.deserialize_bytes(IdVisitor)
		}
	}
}

/// Reads a [`NodeId`] from its text or its bytes (a byte string, or a
/// sequence of numbers from formats without byte strings): 32 bytes are an
/// Ed25519 id, 33 a hybrid one's tag and digest.
struct IdVisitor;

impl IdVisitor {
	/// The id of binary `bytes`, by their length.
	fn id(bytes: &[u8]) -> Option<NodeId> {
		match bytes.len() {
			32 => bytes.as_array().copied().map(NodeId::Ed25519),
			33 => bytes
				.as_array()
				.and_then(NodeId::from_wire)
				.filter(|id| id.kind() == NodeIdKind::Hybrid),
			_ => None,
		}
	}
}

impl<'de> de::Visitor<'de> for IdVisitor {
	type Value = NodeId;

	fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&tr!("node_id.expected"))
	}

	fn visit_str<E: de::Error>(self, text: &str) -> Result<NodeId, E> {
		text.parse().map_err(E::custom)
	}

	fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<NodeId, E> {
		Self::id(bytes).ok_or_else(|| E::invalid_length(bytes.len(), &self))
	}

	fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<NodeId, A::Error> {
		let mut out = [0; 33];
		let mut len = 0;
		while let Some(byte) = seq.next_element()? {
			let slot = out
				.get_mut(len)
				.ok_or_else(|| de::Error::invalid_length(len + 1, &self))?;
			*slot = byte;
			len += 1;
		}
		Self::id(&out[..len]).ok_or_else(|| de::Error::invalid_length(len, &self))
	}
}

/// Why text is not a [`NodeId`].
#[derive(Debug, thiserror::Error)]
pub enum ParseNodeIdError {
	/// None of the hex or base32 forms of either kind.
	#[error("{}", tr!("node_id.invalid_encoding"))]
	Malformed,
	/// 32 bytes that are no Ed25519 public key.
	#[error("{}", tr!("node_id.invalid_key"))]
	NotAKey(#[source] ed25519_dalek::SignatureError),
}

/// The DER of an Ed25519 PKCS#8 key from its algorithm to its seed: the
/// algorithm identifier, then the private key's octet string holding the
/// 32-byte seed's (RFC 8410; v1 and v2 documents alike).
#[cfg(feature = "server")]
const ED25519_PKCS8_SEED: [u8; 11] =
	[0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];

/// The files a [`NodeKey`] lives in, in its directory, and the name its
/// certificates carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyFiles {
	/// The legacy Ed25519 key: PKCS#8 DER, mode 0600. Only nodes created
	/// before the hybrid keys have one; none is made.
	pub key:       &'static str,
	/// The hybrid key: its master seed as PKCS#8 DER, mode 0600.
	pub key_v2:    &'static str,
	/// The legacy key's self-signed certificate, DER. (The hybrid key's is
	/// made in memory when the key loads.)
	pub cert:      &'static str,
	/// The certificates' subject alternative name.
	pub cert_name: &'static str,
}

impl KeyFiles {
	/// A mesh node's keys: `node_key_v2`, and from before it `node_key`
	/// and `node_cert.der`; certificates for `stencil-node`.
	pub const NODE: Self = Self {
		key:       "node_key",
		key_v2:    "node_key_v2",
		cert:      "node_cert.der",
		cert_name: "stencil-node",
	};
}

/// A node's identity: its hybrid key and, on a node created before it, its
/// legacy Ed25519 key, with their certificates (the serving side's;
/// feature `server` makes them).
///
/// The hybrid key is generated on first run, beside an existing Ed25519
/// key when there is one ([`KeyFiles`]), in a directory that must survive
/// reboots: a new key is a new node to every peer. Peers pin the SHA-256 of
/// the certificate's `SubjectPublicKeyInfo`, shown as `SHA256:<base64>`,
/// which for a hybrid key is its id ([`NodeId::fingerprint`]), so pinning
/// one pins the other.
///
/// The hybrid certificate is made when the key loads; while the node has
/// its Ed25519 key, that key vouches for the hybrid one in it (an alias),
/// so peers that knew the Ed25519 id learn the hybrid one.
pub struct NodeKey {
	/// The hybrid key.
	hybrid:      Arc<HybridKey>,
	/// The node it is.
	id:          NodeId,
	/// `SHA256:…` of the hybrid key.
	fingerprint: String,
	/// The hybrid key's self-signed certificate, without an alias: what
	/// the node presents past the legacy cutoff.
	#[cfg(feature = "server")]
	cert:        rustls::pki_types::CertificateDer<'static>,
	/// The hybrid key's certificate with the alias by which the legacy key
	/// vouches for it, when there is a legacy key: what the node presents
	/// before the cutoff.
	#[cfg(feature = "server")]
	alias_cert:  Option<rustls::pki_types::CertificateDer<'static>>,
	/// The Ed25519 key of a node created before the hybrid keys.
	legacy:      Option<LegacyKey>,
}

/// A node's legacy Ed25519 key.
struct LegacyKey {
	/// The Ed25519 seed.
	seed:        [u8; 32],
	/// The node it is (the seed's public key).
	id:          NodeId,
	/// `SHA256:…` of the public key.
	fingerprint: String,
	/// PKCS#8 DER of the key, for the TLS configurations.
	#[cfg(feature = "server")]
	der:         Vec<u8>,
	/// The self-signed certificate.
	#[cfg(feature = "server")]
	cert:        rustls::pki_types::CertificateDer<'static>,
}

#[cfg(feature = "server")]
impl NodeKey {
	/// The keys in `dir` (named by `files`): the hybrid key, generated
	/// (with its directory) when missing, and the Ed25519 key when the
	/// node has one.
	///
	/// # Errors
	/// When the files cannot be read or written, or hold no key of their
	/// kind.
	pub fn load_or_create(dir: &Path, files: KeyFiles) -> io::Result<Self> {
		Self::load_or_create_with_seed(dir, files, None)
	}

	/// Loads an existing identity, or makes the hybrid key from fresh OS
	/// randomness mixed with a boot seed (a cloud machine's, which runs
	/// Unix).
	///
	/// # Errors
	/// As [`NodeKey::load_or_create`], or when the OS has no randomness.
	#[cfg(unix)]
	pub fn load_or_create_seeded(dir: &Path, files: KeyFiles, seed: &[u8; 32]) -> io::Result<Self> {
		match std::fs::metadata(dir.join(files.key_v2)) {
			Ok(_) => return Self::load_or_create(dir, files),
			Err(error) if error.kind() == io::ErrorKind::NotFound => {},
			Err(error) => return Err(error),
		}
		let mut random = [0; 32];
		getrandom::fill(&mut random).map_err(io::Error::other)?;
		Self::load_or_create_seeded_random(dir, files, seed, &random)
	}

	#[cfg(unix)]
	pub(crate) fn load_or_create_seeded_random(
		dir: &Path,
		files: KeyFiles,
		seed: &[u8; 32],
		random: &[u8; 32],
	) -> io::Result<Self> {
		// No workspace HKDF dependency: SHA-256 mixes the independent inputs.
		let mut hash = Sha256::new();
		hash.update(random);
		hash.update(seed);
		Self::load_or_create_with_seed(dir, files, Some(hash.finalize().into()))
	}

	fn load_or_create_with_seed(
		dir: &Path,
		files: KeyFiles,
		new_seed: Option<[u8; 32]>,
	) -> io::Result<Self> {
		let _span = tracing::debug_span!("host_key_load", path = %dir.display()).entered();
		let legacy = LegacyKey::load(dir, files)?;
		let path = dir.join(files.key_v2);
		let hybrid = match std::fs::read(&path) {
			Ok(der) => HybridKey::from_pkcs8(&der).ok_or_else(|| {
				io::Error::new(io::ErrorKind::InvalidData, tr!("node_key.not_hybrid").into_owned())
			})?,
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				let key = match new_seed {
					Some(seed) => HybridKey::from_seed(&seed),
					None => HybridKey::generate().map_err(io::Error::other)?,
				};
				// Private whatever the umask: the directory may be one an
				// application keeps its sockets in.
				stencil_os::fs::private_dirs().recursive(true).create(dir)?;
				write_private(&path, &key.pkcs8())?;
				if let Some(legacy) = &legacy {
					tracing::info!(
						node = %key.id(),
						legacy = %legacy.id,
						"node key upgraded: a hybrid key beside the Ed25519 one"
					);
				}
				key
			},
			Err(error) => return Err(error),
		};
		Ok(Self::assemble(hybrid, legacy, files.cert_name))
	}

	/// A fresh hybrid key and its certificate (for `stencil-node`), held in
	/// memory only: for tests and throwaway nodes.
	///
	/// # Errors
	/// When the OS has no randomness.
	pub fn generate_ephemeral() -> io::Result<Self> {
		let hybrid = HybridKey::generate().map_err(io::Error::other)?;
		Ok(Self::assemble(hybrid, None, KeyFiles::NODE.cert_name))
	}

	/// A fresh hybrid key with a fresh legacy Ed25519 key beside it, as on
	/// an upgraded node, held in memory only: for tests of legacy peers
	/// and aliases.
	///
	/// # Errors
	/// When the OS has no randomness or the Ed25519 certificate cannot be
	/// made.
	#[cfg(any(test, feature = "testing"))]
	pub fn generate_ephemeral_with_legacy() -> io::Result<Self> {
		let mut seeds = [[0; 32]; 2];
		for seed in &mut seeds {
			getrandom::fill(seed).map_err(io::Error::other)?;
		}
		Self::from_seeds(&seeds[0], Some(&seeds[1]))
	}

	/// The keys of the hybrid master `seed` and, when given, the Ed25519
	/// `legacy` seed, held in memory only: for fixtures that need fixed
	/// keys.
	///
	/// # Errors
	/// When the Ed25519 certificate cannot be made.
	#[cfg(any(test, feature = "testing"))]
	pub fn from_seeds(seed: &[u8; 32], legacy: Option<&[u8; 32]>) -> io::Result<Self> {
		let name = KeyFiles::NODE.cert_name;
		let legacy = legacy
			.map(|seed| {
				let key = rcgen::KeyPair::try_from(legacy_pkcs8(seed).as_slice()).map_err(bad)?;
				let cert = self_signed(&key, name)?;
				LegacyKey::from_key(&key, cert)
			})
			.transpose()?;
		Ok(Self::assemble(HybridKey::from_seed(seed), legacy, name))
	}

	/// The identity of `hybrid` and `legacy`, its hybrid certificates named
	/// `name`: one without an alias, and with `legacy` one carrying the
	/// alias by which it vouches for `hybrid`.
	fn assemble(hybrid: HybridKey, legacy: Option<LegacyKey>, name: &str) -> Self {
		use rustls::pki_types::CertificateDer;
		let cert = CertificateDer::from(hybrid.certificate(name, None));
		let alias_cert = legacy.as_ref().map(|legacy| {
			let alias = hybrid.alias(&ed25519_dalek::SigningKey::from_bytes(&legacy.seed));
			CertificateDer::from(hybrid.certificate(name, Some(&alias)))
		});
		let id = hybrid.id();
		Self { hybrid: Arc::new(hybrid), id, fingerprint: id.fingerprint(), cert, alias_cert, legacy }
	}

	/// The hybrid key's self-signed certificate without an alias.
	pub(crate) const fn cert(&self) -> &rustls::pki_types::CertificateDer<'static> {
		&self.cert
	}

	/// The hybrid key's certificate with its legacy key's alias, when the
	/// node has a legacy key.
	pub(crate) const fn alias_cert(&self) -> Option<&rustls::pki_types::CertificateDer<'static>> {
		self.alias_cert.as_ref()
	}

	/// The legacy key's PKCS#8 DER and certificate, when the node has one.
	pub(crate) fn legacy_cert(
		&self,
	) -> Option<(&[u8], &rustls::pki_types::CertificateDer<'static>)> {
		self
			.legacy
			.as_ref()
			.map(|legacy| (legacy.der.as_slice(), &legacy.cert))
	}
}

#[cfg(feature = "server")]
impl LegacyKey {
	/// The Ed25519 key in `dir` (named by `files`) and its certificate
	/// (re-made when lost), when the node has one.
	fn load(dir: &Path, files: KeyFiles) -> io::Result<Option<Self>> {
		let der = match std::fs::read(dir.join(files.key)) {
			Ok(der) => der,
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
			Err(error) => return Err(error),
		};
		let key = rcgen::KeyPair::try_from(der.as_slice()).map_err(bad)?;
		let cert_path = dir.join(files.cert);
		let cert = if let Ok(der) = std::fs::read(&cert_path) {
			rustls::pki_types::CertificateDer::from(der)
		} else {
			let cert = self_signed(&key, files.cert_name)?;
			std::fs::write(&cert_path, cert.as_ref())?;
			cert
		};
		Self::from_key(&key, cert).map(Some)
	}

	/// The legacy identity of `key` with its certificate `cert`.
	fn from_key(
		key: &rcgen::KeyPair,
		cert: rustls::pki_types::CertificateDer<'static>,
	) -> io::Result<Self> {
		use rcgen::PublicKeyData as _;
		let spki = key.subject_public_key_info();
		let der = key.serialize_der();
		let (seed, id) = seed(&der)
			.map(|seed| (seed, NodeId::legacy_from_seed(&seed)))
			.filter(|(_, id)| spki.strip_prefix(&ED25519_SPKI[..]) == Some(id.as_bytes().as_slice()))
			.ok_or_else(|| {
				io::Error::new(io::ErrorKind::InvalidData, tr!("node_id.not_ed25519").into_owned())
			})?;
		Ok(Self { seed, id, fingerprint: crate::tls::fingerprint(&spki), der, cert })
	}
}

impl NodeKey {
	/// The node this key is: its hybrid key's id.
	pub const fn id(&self) -> NodeId {
		self.id
	}

	/// `SHA256:…` of the hybrid public key: what peers pin.
	pub fn fingerprint(&self) -> &str {
		&self.fingerprint
	}

	/// The Ed25519 node it was before the hybrid keys, when it still has
	/// that key.
	pub fn legacy_id(&self) -> Option<NodeId> {
		self.legacy.as_ref().map(|legacy| legacy.id)
	}

	/// `SHA256:…` of the legacy Ed25519 key, when the node still has it:
	/// what peers from before the hybrid keys pinned.
	pub fn legacy_fingerprint(&self) -> Option<&str> {
		self
			.legacy
			.as_ref()
			.map(|legacy| legacy.fingerprint.as_str())
	}

	/// The hybrid key, which signs the handshakes and relay proofs.
	pub(crate) const fn hybrid(&self) -> &Arc<HybridKey> {
		&self.hybrid
	}

	/// The legacy Ed25519 seed, when the node still has it: the relay
	/// alias's key.
	pub(crate) fn legacy_seed(&self) -> Option<&[u8; 32]> {
		self.legacy.as_ref().map(|legacy| &legacy.seed)
	}
}

impl NodeId {
	/// Whether `signature` is this Ed25519 node's signature of `message`
	/// (strict: no small-order points, canonical encodings): how the relay
	/// checks a v1 registration. Never for a hybrid id, which is no key.
	#[cfg(any(test, feature = "testing"))]
	pub(crate) fn verifies(&self, message: &[u8], signature: &[u8; 64]) -> bool {
		let Self::Ed25519(key) = self else {
			return false;
		};
		ed25519_dalek::VerifyingKey::from_bytes(key).is_ok_and(|key| {
			key.verify_strict(message, &ed25519_dalek::Signature::from_bytes(signature))
				.is_ok()
		})
	}
}

impl fmt::Debug for NodeKey {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("NodeKey")
			.field("fingerprint", &self.fingerprint)
			.field("legacy", &self.legacy_fingerprint())
			.finish_non_exhaustive()
	}
}

/// An rcgen failure as an I/O error.
#[cfg(feature = "server")]
fn bad(error: rcgen::Error) -> io::Error {
	io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// A self-signed certificate for `key` naming `name`.
#[cfg(feature = "server")]
fn self_signed(
	key: &rcgen::KeyPair,
	name: &str,
) -> io::Result<rustls::pki_types::CertificateDer<'static>> {
	let params = rcgen::CertificateParams::new(vec![String::from(name)]).map_err(bad)?;
	Ok(params.self_signed(key).map_err(bad)?.der().clone())
}

/// The PKCS#8 (v1) DER of the Ed25519 key of `seed`.
#[cfg(all(feature = "server", any(test, feature = "testing")))]
fn legacy_pkcs8(seed: &[u8; 32]) -> Vec<u8> {
	let mut der = vec![0x30, 0x2e, 0x02, 0x01, 0x00];
	der.extend_from_slice(&ED25519_PKCS8_SEED);
	der.extend_from_slice(seed);
	der
}

/// The 32-byte seed in the DER of an Ed25519 PKCS#8 key.
#[cfg(feature = "server")]
fn seed(der: &[u8]) -> Option<[u8; 32]> {
	let at = der.array_windows().position(|w| w == &ED25519_PKCS8_SEED)? + ED25519_PKCS8_SEED.len();
	der.get(at..)?.first_chunk().copied()
}

/// Writes `bytes` to a new file only its owner can read.
#[cfg(feature = "server")]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
	use std::io::Write as _;
	let mut file = stencil_os::fs::private_files()
		.write(true)
		.create_new(true)
		.open(path)?;
	file.write_all(bytes)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The Ed25519 base point: a valid public key.
	fn base_point() -> NodeId {
		let mut bytes = [0x66; 32];
		bytes[0] = 0x58;
		NodeId::Ed25519(bytes)
	}

	/// 32 bytes that are no point on the curve.
	fn off_curve() -> NodeId {
		let mut bytes = [0; 32];
		bytes[0] = 2;
		NodeId::Ed25519(bytes)
	}

	/// A hybrid id.
	fn hybrid() -> NodeId {
		NodeId::Hybrid([0xab; 32])
	}

	#[test]
	fn ids_parse_from_hex_in_either_case_and_from_base32_to_one_id() {
		let hex = format!("58{}", "66".repeat(31));
		let base32 = "lbtgmztgmztgmztgmztgmztgmztgmztgmztgmztgmztgmztgmzta";
		for text in [hex.clone(), hex.to_uppercase(), base32.to_owned(), base32.to_uppercase()] {
			assert_eq!(text.parse::<NodeId>().expect(&text), base_point(), "{text}");
		}
		assert_eq!(base_point().to_string(), hex, "displays as lowercase hex");
		assert_eq!(base_point().to_base32(), base32);
		assert_eq!(base_point().short(), "5866666666");
		assert_eq!(format!("{:?}", base_point()), format!("NodeId({hex})"));

		let hex = format!("01{}", "ab".repeat(32));
		assert_eq!(hybrid().to_string(), hex);
		let base32 = hybrid().to_base32();
		assert_eq!(base32.len(), 53);
		for text in [hex.clone(), hex.to_uppercase(), base32.clone(), base32.to_uppercase()] {
			assert_eq!(text.parse::<NodeId>().expect(&text), hybrid(), "{text}");
		}
		assert_eq!(hybrid().short(), "ababababab", "the digest's, not the tag's");
	}

	#[test]
	fn text_that_is_no_key_does_not_parse() {
		let text = off_curve().to_string();
		assert!(matches!(text.parse::<NodeId>(), Err(ParseNodeIdError::NotAKey(_))));
		let text = off_curve().to_base32();
		assert!(matches!(text.parse::<NodeId>(), Err(ParseNodeIdError::NotAKey(_))));
		let mut wrong_tag = hybrid().to_wire();
		wrong_tag[0] = 0x02;
		let mut ed25519_tag = hybrid().to_wire();
		ed25519_tag[0] = 0x00;
		for text in [
			String::new(),
			"58".repeat(31),
			format!("{}0", "58".repeat(32)),
			format!("zz{}", "66".repeat(31)),
			// 52 characters outside the alphabet, and spare bits set.
			"a".repeat(51) + "1",
			"lbtgmztgmztgmztgmztgmztgmztgmztgmztgmztgmztgmztgmztb".to_owned(),
			// 33 bytes with another tag than the hybrid one's.
			hex::encode(&wrong_tag),
			hex::encode(&ed25519_tag),
			base32::encode(&wrong_tag),
			base32::encode(&ed25519_tag),
			// 34 bytes.
			format!("01{}", "ab".repeat(33)),
		] {
			assert!(matches!(text.parse::<NodeId>(), Err(ParseNodeIdError::Malformed)), "{text:?}");
		}
	}

	#[test]
	fn the_fingerprint_is_that_of_the_certificate_key() {
		// What Tern pinned for the same key before ids existed: pins taken
		// either way match.
		assert_eq!(base_point().fingerprint(), "SHA256:SuJVzkKh0nUW4/ZG5nXvT/6nOheWfuH1SVwBworu1GA");
		// A hybrid id is its key's digest already.
		let key = HybridKey::from_seed(&[3; 32]);
		assert_eq!(key.id().fingerprint(), crate::tls::fingerprint(key.spki()));
		assert_eq!(NodeId::from_seed(&[3; 32]), key.id());
	}

	#[test]
	fn wire_bytes_name_the_kind_and_unknown_tags_are_none() {
		for id in [base_point(), hybrid()] {
			assert_eq!(NodeId::from_wire(&id.to_wire()), Some(id));
		}
		assert_eq!(base_point().to_wire()[0], 0);
		assert_eq!(hybrid().to_wire()[0], 1);
		let mut unknown = hybrid().to_wire();
		unknown[0] = 2;
		assert_eq!(NodeId::from_wire(&unknown), None);
		assert_ne!(NodeId::Ed25519([1; 32]), NodeId::Hybrid([1; 32]), "the kind is part of the id");
	}

	#[test]
	fn ids_are_hex_text_in_json_and_bytes_in_binary_formats() {
		let id = base_point();
		let json = serde_json::to_string(&id).expect("json");
		assert_eq!(json, format!("\"58{}\"", "66".repeat(31)));
		assert_eq!(serde_json::from_str::<NodeId>(&json).expect("back"), id);
		assert!(
			serde_json::from_str::<NodeId>(&format!("\"{}\"", off_curve())).is_err(),
			"text is checked to be a key"
		);
		let binary = postcard::to_allocvec(&id).expect("postcard");
		assert_eq!(binary.len(), 33, "a length byte and the 32 bytes");
		assert_eq!(&binary[1..], id.as_bytes());
		assert_eq!(postcard::from_bytes::<NodeId>(&binary).expect("back"), id);
		let binary = postcard::to_allocvec(&off_curve()).expect("postcard");
		assert_eq!(postcard::from_bytes::<NodeId>(&binary).expect("bytes as they are"), off_curve());
		assert!(postcard::from_bytes::<NodeId>(&[31; 32]).is_err(), "31 bytes are no id");

		let json = serde_json::to_string(&hybrid()).expect("json");
		assert_eq!(json, format!("\"01{}\"", "ab".repeat(32)));
		assert_eq!(serde_json::from_str::<NodeId>(&json).expect("back"), hybrid());
		let binary = postcard::to_allocvec(&hybrid()).expect("postcard");
		assert_eq!(binary.len(), 34, "a length byte, the tag and the 32 bytes");
		assert_eq!(binary[..2], [33, 1]);
		assert_eq!(postcard::from_bytes::<NodeId>(&binary).expect("back"), hybrid());
		let mut wrong_tag = binary;
		wrong_tag[1] = 0;
		assert!(postcard::from_bytes::<NodeId>(&wrong_tag).is_err(), "33 bytes need the hybrid tag");
		let mut long = vec![34, 1];
		long.extend([0xab; 33]);
		assert!(postcard::from_bytes::<NodeId>(&long).is_err(), "34 bytes are no id");
	}

	#[test]
	fn sequences_of_numbers_read_as_either_kind() {
		let json = serde_json::to_string(hybrid().to_wire().as_slice()).expect("json");
		let mut de = serde_json::Deserializer::from_str(&json);
		assert_eq!(de::Deserializer::deserialize_seq(&mut de, IdVisitor).expect("seq"), hybrid());
		let json = serde_json::to_string(base_point().as_bytes()).expect("json");
		let mut de = serde_json::Deserializer::from_str(&json);
		assert_eq!(de::Deserializer::deserialize_seq(&mut de, IdVisitor).expect("seq"), base_point());
		let json = serde_json::to_string([1u8; 34].as_slice()).expect("json");
		let mut de = serde_json::Deserializer::from_str(&json);
		assert!(de::Deserializer::deserialize_seq(&mut de, IdVisitor).is_err(), "34 numbers");
	}
}
