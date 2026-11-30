# Releasing: signed updates and the mod store

Players' copies of VIper install a release only if its manifest is signed with the **release key**,
an Ed25519 key pair:

* the public keys are `keys/update.pub` (64 hex digits each, one per line), built into
  `viper-patch` and everything that links it; a document signed by any of them is accepted;
* the private key is 64 hex digits (the key seed) that **never** goes into the repository, a file
  in it, a commit, an issue or a log. `viper-release` reads it only from the `VIPER_SIGNING_KEY`
  environment variable.

Whoever holds the private key can ship code to every player, so keep it in a password manager or
an OS keychain and keep a backup on a drive that stays unplugged. Prefer signing on your own machine over giving the key to
CI: a CI job that holds the key runs every build script and action it uses with access to it.
The release workflow signs only when the `VIPER_SIGNING_KEY` secret exists; without it, sign the
two documents yourself (below) and upload the `.sig` files.

## The tool

```sh
cargo run -p viper-release -- keygen                     # once: new key pair (see below)
cargo run -p viper-release -- update-manifest --version 0.2.0 --zip viper-0.2.0-windows.zip \
    --zip-url https://github.com/viper-community/viper/releases/download/v0.2.0/viper-0.2.0-windows.zip \
    --out dist/update-v1.toml
cargo run -p viper-release -- store-index --source store/mods.toml --tag v0.2.0 --out dist/store-v1.toml
VIPER_SIGNING_KEY=... cargo run -p viper-release -- sign dist/update-v1.toml dist/store-v1.toml
cargo run -p viper-release -- verify dist/update-v1.toml dist/store-v1.toml
```

`sign` refuses a key that isn't in `keys/update.pub`, and checks each document the way players'
copies will (kind, format, expiry, versions, http(s) URLs, hashes, paths inside the install folder)
before writing `<file>.sig`.

## A release

Players download one thing: `viper-<version>-windows.zip`, holding `viper.exe`. Everything else on
the release is fetched by installed copies on their own.

1. Set `version` in the root `Cargo.toml` to the new version; it is what installed copies compare
   against, and only a higher version is installed. (VIctory is built into `viper.exe`, so moving
   to a newer VIctory commit is a VIper release like any other.)
2. Build the zip (`.github/workflows/release.yml` shows how) and write `update-v1.toml` from it
   with `--zip` and `--zip-url` (the zip's download address on the release). The manifest lists
   each file in the zip with its SHA-256 and the zip's own; installed copies download the zip,
   check it, take the files out, check them, and self-test the new `viper.exe` before installing.
3. Write `store-v1.toml` from `store/mods.toml`, then sign both.
4. Publish the release: the zip, plus `update-v1.toml`, `update-v1.toml.sig`, `store-v1.toml`,
   `store-v1.toml.sig` and the store's own mods (`viper_waypoint.dll`). The workflow does this when
   the `VIPER_SIGNING_KEY` secret is set; otherwise upload the signed files to the release by hand
   (`gh release upload <tag> ...`). Never upload unsigned ones.

Installed copies read `releases/latest/download/update-v1.toml` and `.../store-v1.toml`, so the
newest release must always carry both.

The trainer is built into `viper.exe`, which copies it to `mods/viper_trainer.dll` on the first
start. After an update, that copy is replaced with the new built-in trainer while it is still the
untouched copy VIper put there; a trainer the player replaced or deleted is left alone.

## Expiry

Every document carries `expires` (180 days unless `--expires-days` says otherwise), and installed
copies refuse an expired one. Without it, anyone between a player and GitHub could keep serving an
old, validly signed manifest or store index forever, so the player would never see a new release or
a revoked mod. So, **before the latest release's documents expire**, even when there is nothing new:

```sh
cargo run -p viper-release -- renew dist/update-v1.toml dist/store-v1.toml
VIPER_SIGNING_KEY=... cargo run -p viper-release -- sign dist/update-v1.toml dist/store-v1.toml
```

and replace the four `.toml`/`.sig` assets on the latest release (`gh release upload --clobber`). If they do expire, installed copies keep
working; they just install nothing until fresh documents are up.

## Changing the store between releases

Edit `store/mods.toml`, write and sign a new `store-v1.toml` (its `serial` is the current time, so it is
newer than any before), and replace the two assets on the latest release.

## A/B tests

A release can go to some installed copies first. Every computer has a fixed **A/B test group**, four
hex digits (`0000` to `ffff`) taken from a hash of its machine ID. The group is never sent anywhere:
every copy downloads the same `update-v1.toml` and works out for itself which release in it is
its own. `viper update` prints the group, and `VIPER_AB_TEST_GROUP=1234` in the environment
overrides it (to try a test release on purpose).

The release for everyone stays at the top of the manifest; test releases are added under it for
ranges of groups (hex, both ends included):

```sh
# the release for everyone, as usual
cargo run -p viper-release -- update-manifest --version 0.2.0 --zip viper-0.2.0-windows.zip --zip-url URL --out dist/update-v1.toml
# the test release, on its own release (tag v0.3.0-beta.1) and with its own zip
cargo run -p viper-release -- update-manifest --version 0.3.0-beta.1 --zip viper-0.3.0-beta.1-windows.zip --zip-url URL --out dist/beta.toml
# offer it to a quarter of all copies, plus one group
cargo run -p viper-release -- add-test --groups 0000-3fff,a7c0 --release dist/beta.toml dist/update-v1.toml
VIPER_SIGNING_KEY=... cargo run -p viper-release -- sign dist/update-v1.toml
```

A copy takes the newest release it may have: the test release when its group is in one of the
ranges and the test release is newer, the release for everyone otherwise. `0000-3fff` is a quarter of
all copies, `0000-00ff` one in 256. Every release in a manifest needs its own version.

* **Widening** a test: run `add-test` again with the same release and wider ranges (it replaces the
  entry), sign, and replace `update-v1.toml` and its `.sig` on the latest release.
* **Ending** it: publish the tested version (or a newer one) as the release for everyone. Copies that
  took the test release keep it until a newer release comes, since nothing is downgraded; so a test
  release that went wrong is fixed with a newer test release for the same groups, then the release
  for everyone moves past it.

Which zip a copy downloads still shows its range to whoever serves the files, so don't treat the
group as secret, only as never reported.

## Mirrors on chain

If GitHub can't be reached, installed copies read a list of mirrors from a smart contract on Base
(an Ethereum L2; a change costs well under a cent) and fetch the same files from them by name:
`update-v1.toml`, `store-v1.toml`, their `.sig` files, the release zip and the store's mods. A
mirror is any http(s) folder holding those files. Entries are full URLs
(`https://dl.example.org/viper`) or a bare IPv4 address or host name with an optional port and
path (`203.0.113.7`, `mirror.example.org:8080/viper`), which are fetched over plain `http://`;
that is safe, since everything is checked against the release key, but https is still better.
The contract holds at most 16 entries of up to 256 bytes each; installed copies use the first 8.

The contract's owner key can only change the list, never sign a release, so it is far less
dangerous than the release key. Still keep it out of the repository and out of CI. The contract
is OpenZeppelin's `Ownable2Step` plus the list: handing it to another wallet takes
`transferOwnership(new)` from the owner and then `acceptOwnership()` from the new wallet, so a
mistyped address can't take it over, and `renounceOwnership` is disabled so it can't end up
ownerless. It is compiled with solc 0.8.24, optimizer on (200 runs), EVM version `cancun`; use the
same settings to verify its source on Basescan.

Setting it up, once:

1. Make a wallet (Rabby or MetaMask), save its seed phrase, and send it about $1 of ETH on Base.
2. In [Remix](https://remix.ethereum.org), open `contracts/StringSetPublisher.sol`, compile it, and
   deploy it with *Injected Provider* while the wallet is on Base. Copy the contract address.
3. Set `REGISTRY_ADDRESS` in `crates/viper-patch/src/registry.rs` to it and ship a release; only
   releases with the address built in use the mirrors.

Changing the list (`pip install web3`):

```sh
export VIPER_REGISTRY=0x...   # the contract
python3 contracts/publish_mirrors.py show
VIPER_REGISTRY_KEY=0x... python3 contracts/publish_mirrors.py set https://dl.example.org/viper 203.0.113.7
```

`set` replaces the whole list. Keep every mirror in step with the latest release: copy all the
files of the release there (renewed documents included) when you publish it.

For testing, `VIPER_REGISTRY` also overrides the built-in address on a player's copy (`off` turns
mirrors off), and `VIPER_REGISTRY_RPC` names the Base endpoint to read through.

## Withdrawing a mod

If a listed mod turns out to be malicious or badly broken, remove its entry and add its SHA-256 to
`store/mods.toml`, then publish the store index as above:

```toml
[[revoked]]
sha256 = "..."
reason = "what it does wrong, in a few words"
```

Every installed copy that reads the index moves any DLL with that hash out of its `mods` folder
(to `mods/.disabled/`) and shows the reason. Keep revoked entries in the list for good.

## Withdrawing a release

Releases are never downgraded, so a bad release is fixed by publishing a newer one. Each update
keeps the program it replaced as `viper.previous.exe`; players can run that until the fix is out.
A new `viper.exe` is only installed after it passed `viper.exe --self-test`, reporting exactly the
manifest's version, so a release whose program can't start can't be installed.

## Changing the document format

The format number is in the file name (`update-v1.toml`). If the format must change, keep publishing
`update-v1.toml` alongside `update-v2.toml`, describing a release whose updater reads v2, so copies
with the old updater get to the new one through it.

## Rotating the key

1. Generate the new key (`keygen --public new.pub`) and append its line to `keys/update.pub`.
2. Ship a release with both keys built in, signed with the old one (or with both:
   `VIPER_SIGNING_KEY=old,new` writes one signature line per key).
3. Once players have had time to update through it, remove the old line and sign with the new key
   only. Copies older than step 2 must update through that release first, so keep its manifest
   around (renewed) for a while.

If a private key is ever exposed, do this at once and say so in the release notes: until a player
has a release without the exposed key, whoever has it can sign updates for that player.
