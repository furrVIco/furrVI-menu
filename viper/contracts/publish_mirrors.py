#!/usr/bin/env python3
"""Reads or replaces the VIper mirror list held by the StringSetPublisher contract on Base.

    python3 contracts/publish_mirrors.py show
    VIPER_REGISTRY_KEY=0x... python3 contracts/publish_mirrors.py set https://dl.example.org/viper 203.0.113.7

Needs `pip install web3`. The contract address comes from VIPER_REGISTRY, the RPC endpoint from
VIPER_REGISTRY_RPC (default https://mainnet.base.org). The owner's private key is read only from
VIPER_REGISTRY_KEY; never put it in a file in this repository.
"""
import os
import sys

from web3 import Web3

ABI = [
    {"inputs": [{"name": "_newItems", "type": "string[]"}], "name": "replaceAll", "outputs": [],
     "stateMutability": "nonpayable", "type": "function"},
    {"inputs": [], "name": "getAll",
     "outputs": [{"name": "values", "type": "string[]"}, {"name": "blockHeight", "type": "uint256"}],
     "stateMutability": "view", "type": "function"},
]


def main(argv):
    if not argv or argv[0] not in ("show", "set"):
        sys.exit(__doc__)
    w3 = Web3(Web3.HTTPProvider(os.environ.get("VIPER_REGISTRY_RPC", "https://mainnet.base.org")))
    address = os.environ.get("VIPER_REGISTRY") or sys.exit("set VIPER_REGISTRY to the contract address")
    contract = w3.eth.contract(address=Web3.to_checksum_address(address), abi=ABI)
    if argv[0] == "set":
        key = os.environ.get("VIPER_REGISTRY_KEY") or sys.exit("set VIPER_REGISTRY_KEY to the owner's key")
        account = w3.eth.account.from_key(key)
        tx = contract.functions.replaceAll(argv[1:]).build_transaction(
            {"from": account.address, "nonce": w3.eth.get_transaction_count(account.address)})
        signed = account.sign_transaction(tx)
        receipt = w3.eth.wait_for_transaction_receipt(w3.eth.send_raw_transaction(signed.raw_transaction))
        if receipt.status != 1:
            sys.exit(f"the transaction failed: {receipt.transactionHash.hex()}")
        print(f"published at block {receipt.blockNumber}")
    values, block = contract.functions.getAll().call()
    print(f"block {block}:")
    for v in values:
        print(f"  {v}")


if __name__ == "__main__":
    main(sys.argv[1:])
