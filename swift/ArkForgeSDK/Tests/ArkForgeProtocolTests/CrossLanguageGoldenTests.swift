import Foundation
import XCTest

@testable import ArkForgeProtocol

final class CrossLanguageGoldenTests: XCTestCase {
  private func bytes(_ hex: String) -> Data {
    var output: [UInt8] = []
    var index = hex.startIndex
    while index < hex.endIndex {
      let next = hex.index(index, offsetBy: 2)
      output.append(UInt8(hex[index..<next], radix: 16)!)
      index = next
    }
    return Data(output)
  }

  func testHandshakeAndRequestMatchRustVectors() {
    XCTAssertEqual(
      ArkForgeHello(sessionKind: .controller).encoded,
      bytes("08011802"))
    XCTAssertEqual(
      ArkForgeRequest(
        requestID: "REQ-1", api: .discoverDevices, payload: Data()
      ).encoded,
      bytes("0a055245512d311003"))
  }

  func testHandshakeRefusalMatchesRustContract() {
    for major: UInt32 in 0...4 {
      for minor: UInt32 in [0, 1, 5, UInt32.max] {
        let refusal = ArkForgeHello.handshakeRefusal(peerMajor: major, peerMinor: minor)
        if major == ArkForgeHello.protocolMajor {
          XCTAssertNil(refusal)
        } else {
          XCTAssertEqual(
            refusal,
            "protocol major \(major) is not compatible with \(ArkForgeHello.protocolMajor)")
        }
      }
    }
  }

  func testImportHeaderAndResponseMatchRustVector() throws {
    XCTAssertEqual(
      ArkForgeImportArtifactRequest(expectedSizeBytes: 300, expectedSHA256: "D").encoded,
      bytes("08ac02120144"))
    XCTAssertEqual(
      ArkForgeImportArtifactRequest(expectedSizeBytes: 0, expectedSHA256: "").encoded,
      Data())
    let response = try ArkForgeImportArtifactResponse.decode(bytes("0a014112014418ac022001"))
    XCTAssertEqual(response.artifactID, "A")
    XCTAssertEqual(response.contentSHA256, "D")
    XCTAssertEqual(response.sizeBytes, 300)
    XCTAssertTrue(response.deduplicated)
  }

  func testPlanRequestMatchesRustVector() {
    let request = ArkForgeMaterializePlanRequest(
      artifactID: "A", profileID: "P", observationID: "O",
      intent: "fullRestore", toolchainID: "T", authorityNamespace: "N",
      bindingID: "B", bindingRevision: 7, stableIdentitySHA256: [0xaa, 0xbb],
      executionPurpose: "primary", authoritySupportKeySHA256: [0xde, 0xad],
      authoritySupportState: "hardwareCampaign", authoritySupportDetail: "AFA-AC-8")
    XCTAssertEqual(
      request.encoded,
      bytes(
        "0a01411201501a014f220b66756c6c526573746f72652a015432014e3a01424007"
          + "4a02aabb52077072696d6172795a02dead6210686172647761726543616d706169676e"
          + "6a084146412d41432d38"))
  }

  func testAssessmentSupportFieldsMatchRustVector() throws {
    let response = try ArkForgeMaterializePlanResponse.decode(
      bytes(
        "124a2a0b756e617661696c61626c6532067075626c696342096d656368616e696373"
          + "4a10686172647761726543616d706169676e5207737570706f7274"
          + "5a0d68617264776172654761746564"))
    guard case .assessment(let assessment) = response else {
      return XCTFail("expected the Rust assessment vector")
    }
    XCTAssertEqual(assessment.availability, "unavailable")
    XCTAssertEqual(assessment.unavailableReason, "public")
    XCTAssertEqual(assessment.mechanicsMaturityKeySHA256, "mechanics")
    XCTAssertEqual(assessment.mechanicsMaturityState, "hardwareCampaign")
    XCTAssertEqual(assessment.authoritySupportKeySHA256, "support")
    XCTAssertEqual(assessment.authoritySupportState, "hardwareGated")
  }

  func testPermitAndManagedReceiptMatchRustVectors() {
    let permit = ArkForgeSubmitStepPermitRequest(
      jobID: "J", requestID: "R", permitCBOR: bytes("a1616101"),
      integrityTag: [0xab, 0xcd], pairingEpoch: 7)
    XCTAssertEqual(
      permit.encoded,
      bytes("0a014a1201521a04a16161012202abcd2807"))

    let receipt = ArkForgeSubmitManagedControlReceiptRequest(
      jobID: "J", requestID: "R", action: .readBuildFacts, accepted: true,
      facts: [ArkForgeKeyValue(key: "build", value: "1")],
      evidenceSHA256: [0x01, 0x02])
    XCTAssertEqual(
      receipt.encoded,
      bytes("0a014a120152180420012a0a0a056275696c6412013132020102"))
  }

  func testEventAndErrorDecodeRustVectors() throws {
    let event = try ArkForgeJobEvent.decode(
      bytes("0a014a1002180120032a0101320772756e6e696e67"))
    XCTAssertEqual(event.jobID, "J")
    XCTAssertEqual(event.sequence, 2)
    XCTAssertEqual(event.kind, .stateChanged)
    XCTAssertEqual(event.atEpochMs, 3)
    XCTAssertEqual(event.journalRecordSHA256, [0x01])
    XCTAssertEqual(event.jobState, "running")

    let response = try ArkForgeResponse.decode(
      bytes("0a01521006180222070a014512026e6f3001"))
    XCTAssertEqual(response.status, .refused)
    XCTAssertEqual(try response.errorBody(), ArkForgeError(code: "E", message: "no"))
  }
}
