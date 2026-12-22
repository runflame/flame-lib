import FlameWallet
import Foundation
import XCTest

/// What the Rust tests cannot see: that the Swift UniFFI generates loads the
/// library, passes records both ways, and turns errors into `FlameError`.
final class FlameWalletTests: XCTestCase {
    func testMnemonicAndAddresses() throws {
        let phrase = try generateMnemonic(wordCount: 12)
        XCTAssertTrue(validateMnemonic(phrase: phrase))

        let seed = try mnemonicToSeed(phrase: phrase, passphrase: "")
        XCTAssertEqual(seed.count, 64)
        let wallet = try Wallet(seed: seed, network: .testnet, nextIndex: 0)
        let first = try wallet.nextAddress()
        XCTAssertEqual(first.path, KeyPath(branch: 0, index: 0))
        XCTAssertTrue(first.receivingAddress.hasPrefix("t1"))
        XCTAssertEqual(first.receivingAddress.count, 196)
        XCTAssertTrue(first.receivingAddress.dropFirst(98).hasPrefix("i1"))
        XCTAssertEqual(wallet.nextIndex(), 1)

        let predicate = try receivingAddressToPredicate(address: first.receivingAddress, network: .testnet)
        XCTAssertEqual(predicate, first.predicate)
        XCTAssertEqual(try predicateToTrackingAddress(predicate: predicate, network: .testnet), first.trackingAddress)
        XCTAssertTrue(validateReceivingAddress(address: first.receivingAddress, network: .testnet))
        XCTAssertTrue(validateTrackingAddress(address: first.trackingAddress, network: .testnet))
        XCTAssertEqual(try wallet.owns(predicate: predicate, gap: 0), KeyPath(branch: 0, index: 0))
        XCTAssertTrue(wallet.receivingKey().hasPrefix("testrecv1"))
        XCTAssertTrue(try wallet.viewKey().hasPrefix("testview1"))

        let view = try Wallet.fromViewKey(viewKey: wallet.viewKey(), network: .testnet, nextIndex: wallet.nextIndex())
        let receive = try Wallet.fromReceivingKey(receivingKey: wallet.receivingKey(), network: .testnet, nextIndex: wallet.nextIndex())
        XCTAssertEqual(wallet.kind(), .spend)
        XCTAssertEqual(view.kind(), .view)
        XCTAssertEqual(receive.kind(), .receive)
        XCTAssertEqual(try view.owns(predicate: predicate, gap: 0), KeyPath(branch: 0, index: 0))
        XCTAssertEqual(try receive.owns(predicate: predicate, gap: 0), KeyPath(branch: 0, index: 0))
        XCTAssertThrowsError(try receive.viewKey()) { error in
            guard case FlameError.NotPermitted(_, let needs) = error else {
                return XCTFail("expected NotPermitted, got \(error)")
            }
            XCTAssertEqual(needs, .view)
        }
    }

    func testErrorsNameTheField() {
        XCTAssertThrowsError(try decodeContract(bytes: Data([1, 2, 3]))) { error in
            guard case FlameError.InvalidBytes(let what, _) = error else {
                return XCTFail("expected InvalidBytes, got \(error)")
            }
            XCTAssertEqual(what, "contract")
        }
        XCTAssertThrowsError(try Wallet(seed: Data(count: 63), network: .testnet, nextIndex: 0)) { error in
            guard case FlameError.InvalidSeed = error else {
                return XCTFail("expected InvalidSeed, got \(error)")
            }
        }
    }
}
