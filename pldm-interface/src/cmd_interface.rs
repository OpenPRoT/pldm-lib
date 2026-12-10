// Copyright 2025
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use crate::control_context::{ControlContext, CtrlCmdResponder, ProtocolCapability};
use crate::error::MsgHandlerError;
use crate::firmware_device::fd_context::FirmwareDeviceContext;
use crate::firmware_device::fd_ops::FdOps;
use crate::platform::pdr_provider::PdrProvider;
use crate::platform::platform_context::PlatformContext;
use core::sync::atomic::{AtomicBool, Ordering};
use pldm_common::codec::{PldmCodec, PldmCodecError};
use pldm_common::protocol::base::{
    PldmBaseCompletionCode, PldmControlCmd, PldmFailureResponse, PldmMsgHeader, PldmSupportedType,
    PLDM_MSG_HEADER_LEN,
};
use pldm_common::protocol::firmware_update::FwUpdateCmd;
use pldm_common::protocol::platform::PldmPlatformCmd;
use pldm_common::util::mctp_transport::{
    construct_mctp_pldm_msg, extract_pldm_msg, PLDM_MSG_OFFSET,
};

pub type PldmCompletionErrorCode = u8;

// Map a handler error to the completion code sent to the requester, so a
// failure the requester can act on (e.g. NOT_READY) is not flattened into a
// generic ERROR. Exhaustive so a new `MsgHandlerError` variant forces a choice.
fn handler_error_code(e: &MsgHandlerError) -> u8 {
    let code = match e {
        MsgHandlerError::NotReady => PldmBaseCompletionCode::NotReady,
        MsgHandlerError::Codec(PldmCodecError::BufferTooShort) => {
            PldmBaseCompletionCode::InvalidLength
        }
        MsgHandlerError::Codec(PldmCodecError::InvalidData | PldmCodecError::Unsupported) => {
            PldmBaseCompletionCode::InvalidData
        }
        MsgHandlerError::PldmCommon(_)
        | MsgHandlerError::Util(_)
        | MsgHandlerError::FdOps(_)
        | MsgHandlerError::FdInitiatorModeError
        | MsgHandlerError::T1Timeout => PldmBaseCompletionCode::Error,
    };
    code as u8
}

// Helper function to write a failure response message into payload
pub(crate) fn generate_failure_response(
    payload: &mut [u8],
    completion_code: u8,
) -> Result<usize, MsgHandlerError> {
    let header = PldmMsgHeader::decode(payload).map_err(MsgHandlerError::Codec)?;
    write_failure_response(&header, payload, completion_code)
}

// Write a failure response for the request described by `req_hdr` into payload.
// Takes the header by value so the caller can use a copy saved before a handler
// ran, since handlers decode and encode in `payload` and may leave it partly
// overwritten when they fail.
fn write_failure_response(
    req_hdr: &PldmMsgHeader<[u8; PLDM_MSG_HEADER_LEN]>,
    payload: &mut [u8],
    completion_code: u8,
) -> Result<usize, MsgHandlerError> {
    let resp = PldmFailureResponse {
        hdr: req_hdr.into_response(),
        completion_code,
    };
    resp.encode(payload).map_err(MsgHandlerError::Codec)
}

/// Completion code for a request that failed to decode. A message that is too
/// short is INVALID_LENGTH; any other decode failure is INVALID_DATA.
pub(crate) fn decode_failure_code(err: PldmCodecError) -> u8 {
    match err {
        PldmCodecError::BufferTooShort => PldmBaseCompletionCode::InvalidLength as u8,
        PldmCodecError::InvalidData | PldmCodecError::Unsupported => {
            PldmBaseCompletionCode::InvalidData as u8
        }
    }
}

pub struct CmdInterface<'a, O: FdOps, P: PdrProvider> {
    pub ctrl_ctx: ControlContext<'a>,
    pub fd_ctx: FirmwareDeviceContext<'a, O>,
    pub plat_ctx: PlatformContext<'a, P>,
    busy: AtomicBool,
}

impl<'a, O: FdOps, P: PdrProvider> CmdInterface<'a, O, P> {
    pub fn new(
        protocol_capabilities: &'a [ProtocolCapability],
        fd_ctx: FirmwareDeviceContext<'a, O>,
        plat_ctx: PlatformContext<'a, P>,
    ) -> Self {
        let ctrl_ctx = ControlContext::new(protocol_capabilities);
        Self {
            ctrl_ctx,
            fd_ctx,
            plat_ctx,
            busy: AtomicBool::new(false),
        }
    }

    pub fn is_update_mode(&self) -> bool {
        self.fd_ctx.is_update_mode()
    }

    pub fn handle_responder_msg(&mut self, msg_buf: &mut [u8]) -> Result<usize, MsgHandlerError> {
        // Process the request
        let resp_len = self.process_request(msg_buf)?;

        Ok(resp_len)
    }

    /// Generate the next FD-initiated PLDM request into `msg_buf`.
    ///
    /// Sets the MCTP message-type byte at `msg_buf[0]` and writes the PLDM
    /// request starting at `msg_buf[1]`.
    ///
    /// Returns `Ok(None)` when no request is pending (nothing to send).
    /// Returns `Ok(Some(n))` where `n` is the total number of bytes written
    /// to `msg_buf` (1 MCTP header byte + `n - 1` PLDM bytes) when a request
    /// was generated.
    pub fn generate_initiator_request(
        &mut self,
        msg_buf: &mut [u8],
    ) -> Result<Option<usize>, MsgHandlerError> {
        let payload = construct_mctp_pldm_msg(msg_buf).map_err(MsgHandlerError::Util)?;
        let pldm_len = self.fd_ctx.fd_progress(payload)?;
        Ok((pldm_len > 0).then_some(pldm_len))
    }

    /// Process a received FD-initiated PLDM response from `msg_buf`.
    ///
    /// `msg_buf[0]` must be the MCTP message-type byte (0x01).
    /// `msg_buf[1..]` must contain the PLDM response payload.
    pub fn process_initiator_response(
        &mut self,
        msg_buf: &mut [u8],
    ) -> Result<(), MsgHandlerError> {
        let payload = extract_pldm_msg(msg_buf).map_err(MsgHandlerError::Util)?;
        self.fd_ctx.handle_response(payload)
    }

    fn process_request(&mut self, msg_buf: &mut [u8]) -> Result<usize, MsgHandlerError> {
        // Check if the handler is busy processing a request
        if self.busy.load(Ordering::SeqCst) {
            return Err(MsgHandlerError::NotReady);
        }

        self.busy.store(true, Ordering::SeqCst);

        // Get the pldm payload from msg_buf
        let payload = &mut msg_buf[PLDM_MSG_OFFSET..];
        let reserved_len = PLDM_MSG_OFFSET;

        let (pldm_type, cmd_opcode) = match self.preprocess_request(payload) {
            Ok(result) => result,
            Err(e) => {
                self.busy.store(false, Ordering::SeqCst);
                return Ok(reserved_len + generate_failure_response(payload, e)?);
            }
        };

        // Save the request header now: a handler may overwrite part of `payload`
        // with a response before it fails.
        let req_hdr = match PldmMsgHeader::decode(payload) {
            Ok(hdr) => hdr,
            Err(e) => {
                self.busy.store(false, Ordering::SeqCst);
                return Err(MsgHandlerError::Codec(e));
            }
        };

        let resp_len = match pldm_type {
            PldmSupportedType::Base => self.process_control_cmd(cmd_opcode, payload),
            PldmSupportedType::FwUpdate => self.process_fw_update_cmd(cmd_opcode, payload),
            PldmSupportedType::Platform => self.process_platform_cmd(cmd_opcode, payload),
            // `preprocess_request` rejects a type the capability table does
            // not declare, and the table this crate ships declares no other
            // type, so the remaining variants cannot reach this point; the
            // arm exists because the enumeration still carries them.
            _ => {
                unreachable!()
            }
        };

        self.busy.store(false, Ordering::SeqCst);

        match resp_len {
            Ok(bytes) => Ok(reserved_len + bytes),
            // Answer the requester instead of leaving it waiting, with a code
            // that reflects the error kind. If the failure response cannot be
            // written (e.g. buffer too small), return the original error.
            Err(e) => match write_failure_response(&req_hdr, payload, handler_error_code(&e)) {
                Ok(bytes) => Ok(reserved_len + bytes),
                Err(_) => Err(e),
            },
        }
    }

    fn process_control_cmd(
        &self,
        cmd_opcode: u8,
        payload: &mut [u8],
    ) -> Result<usize, MsgHandlerError> {
        match PldmControlCmd::try_from(cmd_opcode) {
            Ok(cmd) => match cmd {
                PldmControlCmd::GetTid => self.ctrl_ctx.get_tid_rsp(payload),
                PldmControlCmd::SetTid => self.ctrl_ctx.set_tid_rsp(payload),
                PldmControlCmd::GetPldmTypes => self.ctrl_ctx.get_pldm_types_rsp(payload),
                PldmControlCmd::GetPldmCommands => self.ctrl_ctx.get_pldm_commands_rsp(payload),
                PldmControlCmd::GetPldmVersion => self.ctrl_ctx.get_pldm_version_rsp(payload),
            },
            Err(_) => {
                generate_failure_response(payload, PldmBaseCompletionCode::UnsupportedPldmCmd as u8)
            }
        }
    }

    fn process_fw_update_cmd(
        &mut self,
        cmd_opcode: u8,
        payload: &mut [u8],
    ) -> Result<usize, MsgHandlerError> {
        match FwUpdateCmd::try_from(cmd_opcode) {
            Ok(cmd) => match cmd {
                FwUpdateCmd::QueryDeviceIdentifiers => self.fd_ctx.query_devid_rsp(payload),
                FwUpdateCmd::GetFirmwareParameters => {
                    self.fd_ctx.get_firmware_parameters_rsp(payload)
                }
                FwUpdateCmd::RequestUpdate => self.fd_ctx.request_update_rsp(payload),
                FwUpdateCmd::PassComponentTable => self.fd_ctx.pass_component_rsp(payload),
                FwUpdateCmd::UpdateComponent => self.fd_ctx.update_component_rsp(payload),

                FwUpdateCmd::ActivateFirmware => self.fd_ctx.activate_firmware_rsp(payload),
                FwUpdateCmd::CancelUpdateComponent => {
                    self.fd_ctx.cancel_update_component_rsp(payload)
                }
                FwUpdateCmd::CancelUpdate => self.fd_ctx.cancel_update_rsp(payload),
                FwUpdateCmd::UpdateSecurityRevision => {
                    self.fd_ctx.update_security_revision_rsp(payload)
                }
                FwUpdateCmd::GetStatus => self.fd_ctx.get_status_rsp(payload),
                FwUpdateCmd::ActivatePendingComponentImage => {
                    self.fd_ctx.activate_pending_component_image_rsp(payload)
                }
                _ => generate_failure_response(
                    payload,
                    PldmBaseCompletionCode::UnsupportedPldmCmd as u8,
                ),
            },
            Err(_) => {
                generate_failure_response(payload, PldmBaseCompletionCode::UnsupportedPldmCmd as u8)
            }
        }
    }

    fn process_platform_cmd(
        &mut self,
        cmd_opcode: u8,
        payload: &mut [u8],
    ) -> Result<usize, MsgHandlerError> {
        match PldmPlatformCmd::try_from(cmd_opcode) {
            Ok(cmd) => match cmd {
                PldmPlatformCmd::GetPdrRepositoryInfo => {
                    self.plat_ctx.get_pdr_repository_info_rsp(payload)
                }
                PldmPlatformCmd::GetPdr => self.plat_ctx.get_pdr_rsp(payload),
                // The remaining Type 2 opcodes have no handler yet.
                // `preprocess_request` refuses them first while the
                // capability table leaves them out, so this arm answers
                // only a command the table lists without a handler.
                _ => generate_failure_response(
                    payload,
                    PldmBaseCompletionCode::UnsupportedPldmCmd as u8,
                ),
            },
            Err(_) => {
                generate_failure_response(payload, PldmBaseCompletionCode::UnsupportedPldmCmd as u8)
            }
        }
    }

    fn preprocess_request(
        &self,
        payload: &[u8],
    ) -> Result<(PldmSupportedType, u8), PldmCompletionErrorCode> {
        let header = PldmMsgHeader::decode(payload)
            .map_err(|_| PldmBaseCompletionCode::InvalidData as u8)?;
        if !(header.is_request() && header.is_hdr_ver_valid()) {
            Err(PldmBaseCompletionCode::InvalidData as u8)?;
        }

        let pldm_type = PldmSupportedType::try_from(header.pldm_type())
            .map_err(|_| PldmBaseCompletionCode::InvalidPldmType as u8)?;

        if !self.ctrl_ctx.is_supported_type(pldm_type) {
            Err(PldmBaseCompletionCode::InvalidPldmType as u8)?;
        }

        let cmd_opcode = header.cmd_code();
        if self.ctrl_ctx.is_supported_command(pldm_type, cmd_opcode) {
            Ok((pldm_type, cmd_opcode))
        } else {
            Err(PldmBaseCompletionCode::UnsupportedPldmCmd as u8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PLATFORM_SUPPORTED_COMMANDS, PLDM_PROTOCOL_CAPABILITIES};
    use crate::firmware_device::fd_ops::{ComponentOperation, FdOpsError};
    use crate::platform::pdr_provider::PdrProvider;
    use pldm_common::message::firmware_update::activate_pending_component_image::{
        PendingComponent, PendingComponentResult,
    };
    use pldm_common::message::firmware_update::apply_complete::ApplyResult;
    use pldm_common::message::firmware_update::get_fw_params::FirmwareParameters;
    use pldm_common::message::firmware_update::get_status::ProgressPercent;
    use pldm_common::message::firmware_update::request_cancel::{
        NonFunctioningComponentBitmap, NonFunctioningComponentIndication,
    };
    use pldm_common::message::firmware_update::transfer_complete::TransferResult;
    use pldm_common::message::firmware_update::update_security_revision::{
        SecurityRevisionComponent, SecurityRevisionResult,
    };
    use pldm_common::message::firmware_update::verify_complete::VerifyResult;
    use pldm_common::message::platform::get_pdr::{GetPdrRequest, DATA_TRANSFER_HANDLE_NONE};
    use pldm_common::message::platform::get_pdr_repository_info::{
        GetPdrRepositoryInfoRequest, PdrRepositoryInfo, DATA_TRANSFER_HANDLE_TIMEOUT_NONE,
    };
    use pldm_common::message::platform::pdr_transfer::PdrRecord;
    use pldm_common::protocol::base::{PldmMsgType, PLDM_FAILURE_RESP_LEN, PLDM_MSG_HEADER_LEN};
    use pldm_common::protocol::firmware_update::{ComponentResponseCode, Descriptor, PldmFdTime};
    use pldm_common::protocol::platform::{
        PdrRepositoryState, PlatformTransferOperationFlag, PldmPlatformCmd, Timestamp104,
    };
    use pldm_common::util::fw_component::FirmwareComponent;

    #[test]
    fn test_decode_failure_code() {
        assert_eq!(
            decode_failure_code(PldmCodecError::BufferTooShort),
            PldmBaseCompletionCode::InvalidLength as u8
        );
        assert_eq!(
            decode_failure_code(PldmCodecError::InvalidData),
            PldmBaseCompletionCode::InvalidData as u8
        );
        assert_eq!(
            decode_failure_code(PldmCodecError::Unsupported),
            PldmBaseCompletionCode::InvalidData as u8
        );
    }

    #[test]
    fn handler_error_code_maps_each_kind() {
        let code = |e| handler_error_code(&e);
        assert_eq!(
            code(MsgHandlerError::NotReady),
            PldmBaseCompletionCode::NotReady as u8
        );
        assert_eq!(
            code(MsgHandlerError::Codec(PldmCodecError::BufferTooShort)),
            PldmBaseCompletionCode::InvalidLength as u8
        );
        assert_eq!(
            code(MsgHandlerError::Codec(PldmCodecError::InvalidData)),
            PldmBaseCompletionCode::InvalidData as u8
        );
        assert_eq!(
            code(MsgHandlerError::Codec(PldmCodecError::Unsupported)),
            PldmBaseCompletionCode::InvalidData as u8
        );
        assert_eq!(
            code(MsgHandlerError::FdOps(FdOpsError::ApplyError)),
            PldmBaseCompletionCode::Error as u8
        );
        assert_eq!(
            code(MsgHandlerError::T1Timeout),
            PldmBaseCompletionCode::Error as u8
        );
        assert_eq!(
            code(MsgHandlerError::FdInitiatorModeError),
            PldmBaseCompletionCode::Error as u8
        );
    }

    #[test]
    fn failure_response_uses_saved_header_not_payload() {
        let hdr = PldmMsgHeader::new(
            0x07,
            pldm_common::protocol::base::PldmMsgType::Request,
            PldmSupportedType::FwUpdate,
            FwUpdateCmd::RequestUpdate as u8,
        );
        // Payload no longer holds the request header, as after a failed handler.
        let mut payload = [0xFFu8; 8];
        let len = write_failure_response(&hdr, &mut payload, PldmBaseCompletionCode::Error as u8)
            .unwrap();
        assert_eq!(len, PLDM_FAILURE_RESP_LEN);

        let resp = PldmFailureResponse::decode(&payload[..len]).unwrap();
        assert_eq!(resp.hdr.instance_id(), 0x07);
        assert_eq!(resp.hdr.cmd_code(), FwUpdateCmd::RequestUpdate as u8);
        assert!(!resp.hdr.is_request());
        assert_eq!(
            { resp.completion_code },
            PldmBaseCompletionCode::Error as u8
        );
    }

    #[test]
    fn failure_response_buffer_too_short() {
        let hdr = PldmMsgHeader::new(
            0x01,
            pldm_common::protocol::base::PldmMsgType::Request,
            PldmSupportedType::Base,
            PldmControlCmd::GetTid as u8,
        );
        let mut payload = [0u8; PLDM_FAILURE_RESP_LEN - 1];
        assert!(write_failure_response(&hdr, &mut payload, 0x01).is_err());
    }

    const MSG_BUFFER_LEN: usize = 256;
    const RECORD: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    /// Stands in for the firmware device, since each test builds a
    /// `FirmwareDeviceContext` to pass to `CmdInterface::new`. The Type 2
    /// paths under test never call it, so each call refuses where
    /// `FdOpsError` has a variant for it and returns a neutral value
    /// otherwise.
    struct StubFdOps;

    impl FdOps for StubFdOps {
        fn get_device_identifiers(&self, _: &mut [Descriptor]) -> Result<usize, FdOpsError> {
            Err(FdOpsError::DeviceIdentifiersError)
        }

        fn get_firmware_parms(&self, _: &mut FirmwareParameters) -> Result<(), FdOpsError> {
            Err(FdOpsError::FirmwareParametersError)
        }

        fn get_xfer_size(&self, _: usize) -> Result<usize, FdOpsError> {
            Err(FdOpsError::TransferSizeError)
        }

        fn handle_component(
            &self,
            _: &FirmwareComponent,
            _: &FirmwareParameters,
            _: ComponentOperation,
        ) -> Result<ComponentResponseCode, FdOpsError> {
            Err(FdOpsError::ComponentError)
        }

        fn query_download_offset_and_length(
            &self,
            _: &FirmwareComponent,
        ) -> Result<(usize, usize), FdOpsError> {
            Err(FdOpsError::FwDownloadError)
        }

        fn download_fw_data(
            &self,
            _: usize,
            _: &[u8],
            _: &FirmwareComponent,
        ) -> Result<TransferResult, FdOpsError> {
            Err(FdOpsError::FwDownloadError)
        }

        fn is_download_complete(&self, _: &FirmwareComponent) -> bool {
            false
        }

        fn query_download_progress(
            &self,
            _: &FirmwareComponent,
            _: &mut ProgressPercent,
        ) -> Result<(), FdOpsError> {
            Err(FdOpsError::FwDownloadError)
        }

        fn verify(
            &self,
            _: &FirmwareComponent,
            _: &mut ProgressPercent,
        ) -> Result<VerifyResult, FdOpsError> {
            Err(FdOpsError::VerifyError)
        }

        fn apply(
            &self,
            _: &FirmwareComponent,
            _: &mut ProgressPercent,
        ) -> Result<ApplyResult, FdOpsError> {
            Err(FdOpsError::ApplyError)
        }

        fn activate(&self, _: u8, _: &mut u16) -> Result<u8, FdOpsError> {
            Err(FdOpsError::ActivateError)
        }

        fn cancel_update_component(&self, _: &FirmwareComponent) -> Result<(), FdOpsError> {
            Err(FdOpsError::CancelUpdateError)
        }

        fn handle_pending_component(
            &self,
            _: &PendingComponent,
            _: &FirmwareParameters,
        ) -> Result<PendingComponentResult, FdOpsError> {
            Err(FdOpsError::ComponentError)
        }

        fn update_security_revision(
            &self,
            _: &SecurityRevisionComponent,
            _: &FirmwareParameters,
        ) -> Result<SecurityRevisionResult, FdOpsError> {
            Err(FdOpsError::SecurityRevisionError)
        }

        // FdOpsError carries no variant for this query, so the stub answers
        // that every component functions rather than refusing.
        fn get_non_functional_component_info(
            &self,
        ) -> Result<
            (
                NonFunctioningComponentIndication,
                NonFunctioningComponentBitmap,
            ),
            FdOpsError,
        > {
            Ok((
                NonFunctioningComponentIndication::ComponentsFunctioning,
                NonFunctioningComponentBitmap::new(0),
            ))
        }

        // The Type 2 paths under test read no clock, so a fixed zero is
        // enough and this signature returns no Result to refuse with.
        fn now(&self) -> PldmFdTime {
            0
        }
    }

    /// A one-record repository, enough for the dispatch to answer.
    struct StubPdrProvider;

    impl PdrProvider for StubPdrProvider {
        fn repository_info(&self) -> PdrRepositoryInfo {
            PdrRepositoryInfo {
                repository_state: PdrRepositoryState::Available,
                update_time: Timestamp104::unknown(),
                oem_update_time: Timestamp104::unknown(),
                record_count: 1,
                repository_size: RECORD.len() as u32,
                largest_record_size: RECORD.len() as u32,
                data_transfer_handle_timeout: DATA_TRANSFER_HANDLE_TIMEOUT_NONE,
            }
        }

        fn record(&self, _: u32) -> Option<PdrRecord<'_>> {
            Some(PdrRecord {
                record_handle: 1,
                next_record_handle: 0,
                record_change_number: 0,
                data: &RECORD,
            })
        }
    }

    /// Encodes the Type 2 request `opcode` names, so every declared command
    /// is driven through the same path a requester would use.
    ///
    /// An opcode with no builder of its own gets a header-only request,
    /// which is a complete GetPDRRepositoryInfo and enough for any command
    /// the dispatch is going to refuse before reading a field.
    fn encode_platform_request(buffer: &mut [u8], opcode: u8) {
        let payload = &mut buffer[PLDM_MSG_OFFSET..];
        if PldmPlatformCmd::try_from(opcode) == Ok(PldmPlatformCmd::GetPdr) {
            GetPdrRequest::new(
                0x01,
                PldmMsgType::Request,
                0,
                DATA_TRANSFER_HANDLE_NONE,
                PlatformTransferOperationFlag::GetFirstPart,
                64,
                0,
            )
            .encode(payload)
            .unwrap();
            return;
        }
        GetPdrRepositoryInfoRequest {
            hdr: PldmMsgHeader::new(
                0x01,
                PldmMsgType::Request,
                PldmSupportedType::Platform,
                opcode,
            ),
        }
        .encode(payload)
        .unwrap();
    }

    #[test]
    fn test_declared_platform_commands_are_all_dispatched() {
        // The capability table and the dispatch sit in different files, so
        // a command declared without a handler would otherwise reach a
        // requester as a refusal only at run time on the wire.
        let ops = StubFdOps;
        let pdr = StubPdrProvider;
        let mut iface = CmdInterface::new(
            &PLDM_PROTOCOL_CAPABILITIES,
            FirmwareDeviceContext::new(&ops),
            PlatformContext::new(&pdr),
        );

        for opcode in PLATFORM_SUPPORTED_COMMANDS {
            let mut msg_buf = [0u8; MSG_BUFFER_LEN];
            encode_platform_request(&mut msg_buf, opcode);
            let len = iface.handle_responder_msg(&mut msg_buf).unwrap();
            let payload = &msg_buf[PLDM_MSG_OFFSET..len];
            assert_eq!(
                payload[PLDM_MSG_HEADER_LEN],
                PldmBaseCompletionCode::Success as u8,
                "declared command {opcode:#04x} was not answered"
            );
        }
    }

    #[test]
    fn test_undeclared_platform_command_is_refused() {
        // GetPDRRepositorySignature is a legal Type 2 opcode with no
        // handler yet, so the capability table must keep it out and the
        // preprocessing must refuse it.
        let ops = StubFdOps;
        let pdr = StubPdrProvider;
        let mut iface = CmdInterface::new(
            &PLDM_PROTOCOL_CAPABILITIES,
            FirmwareDeviceContext::new(&ops),
            PlatformContext::new(&pdr),
        );

        let opcode = PldmPlatformCmd::GetPdrRepositorySignature as u8;
        assert!(!PLATFORM_SUPPORTED_COMMANDS.contains(&opcode));

        let mut msg_buf = [0u8; MSG_BUFFER_LEN];
        encode_platform_request(&mut msg_buf, opcode);

        let len = iface.handle_responder_msg(&mut msg_buf).unwrap();
        assert_eq!(len, PLDM_MSG_OFFSET + PLDM_FAILURE_RESP_LEN);
        let resp = PldmFailureResponse::decode(&msg_buf[PLDM_MSG_OFFSET..len]).unwrap();
        assert_eq!(
            resp.completion_code,
            PldmBaseCompletionCode::UnsupportedPldmCmd as u8
        );
    }
}
