// SPDX-License-Identifier: MIT
// The VIper mirror list: http(s) folders that serve the same signed release and store files as the
// main source. Only the owner can change it; anyone can read it with getAll(). See docs/releasing.md.
//
// Clients trust nothing here but availability: everything fetched from a mirror is checked against
// the release signing key, which this contract never sees.
pragma solidity 0.8.24;

import "@openzeppelin/contracts@5.1.0/access/Ownable2Step.sol";

contract StringSetPublisher is Ownable2Step {
    /// Keeps getAll() cheap enough for any public RPC endpoint to answer.
    uint256 public constant MAX_ITEMS = 16;
    uint256 public constant MAX_LENGTH = 256;

    string[] private items;
    /// The block of the last change.
    uint256 public updatedAt;

    event Published(uint256 blockHeight, uint256 count);

    error TooManyItems();
    error ItemTooLong(uint256 index);
    error RenounceDisabled();

    constructor() Ownable(msg.sender) {
        updatedAt = block.number;
    }

    function getAll() external view returns (string[] memory values, uint256 blockHeight) {
        return (items, updatedAt);
    }

    function replaceAll(string[] calldata _newItems) external onlyOwner {
        if (_newItems.length > MAX_ITEMS) revert TooManyItems();
        delete items;
        for (uint256 i = 0; i < _newItems.length; i++) {
            if (bytes(_newItems[i]).length > MAX_LENGTH) revert ItemTooLong(i);
            items.push(_newItems[i]);
        }
        _changed();
    }

    function add(string calldata _value) external onlyOwner {
        if (items.length >= MAX_ITEMS) revert TooManyItems();
        if (bytes(_value).length > MAX_LENGTH) revert ItemTooLong(items.length);
        items.push(_value);
        _changed();
    }

    /// An owner-less list could never be fixed again; hand it over with transferOwnership instead.
    function renounceOwnership() public view override onlyOwner {
        revert RenounceDisabled();
    }

    function _changed() private {
        updatedAt = block.number;
        emit Published(block.number, items.length);
    }
}
