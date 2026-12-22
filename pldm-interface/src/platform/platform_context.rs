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

//! Responder state for PLDM Type 2, Platform Monitoring and Control.

use crate::cmd_interface::{decode_failure_code, generate_failure_response};
use crate::error::MsgHandlerError;
use crate::platform::pdr_provider::PdrProvider;
use pldm_common::codec::{PldmCodec, PldmCodecWithLifetime};
use pldm_common::message::platform::get_pdr::{max_record_data_len, GetPdrRequest, GetPdrResponse};
use pldm_common::message::platform::get_pdr_repository_info::{
    GetPdrRepositoryInfoRequest, GetPdrRepositoryInfoResponse,
};
use pldm_common::message::platform::pdr_transfer::PdrTransferState;

/// Holds the Type 2 responder state, which is the multipart GetPDR
/// position and the repository the records come from.
pub struct PlatformContext<'a, P: PdrProvider> {
    pdr: &'a P,
    transfer: PdrTransferState,
}

impl<'a, P: PdrProvider> PlatformContext<'a, P> {
    pub fn new(pdr: &'a P) -> Self {
        Self {
            pdr,
            transfer: PdrTransferState::new(),
        }
    }

    /// Answers GetPDRRepositoryInfo, DSP0248 clause 26.1.
    ///
    /// # Errors
    ///
    /// Returns `Codec` when the response does not fit the payload buffer.
    pub fn get_pdr_repository_info_rsp(
        &self,
        payload: &mut [u8],
    ) -> Result<usize, MsgHandlerError> {
        let req = match GetPdrRepositoryInfoRequest::decode(payload) {
            Ok(req) => req,
            Err(e) => return generate_failure_response(payload, decode_failure_code(e)),
        };
        let resp =
            GetPdrRepositoryInfoResponse::new(req.hdr.instance_id(), &self.pdr.repository_info());
        resp.encode(payload).map_err(MsgHandlerError::Codec)
    }

    /// Answers GetPDR, DSP0248 clause 26.2, advancing the multipart
    /// transfer this context holds.
    ///
    /// Every rejection the transfer reports becomes a completion code, so a
    /// requester asking for a record that does not exist, or resuming a
    /// transfer with a stale handle, receives a failure response rather
    /// than a decode error.
    ///
    /// # Errors
    ///
    /// Returns `Codec` when the response does not fit the payload buffer.
    pub fn get_pdr_rsp(&mut self, payload: &mut [u8]) -> Result<usize, MsgHandlerError> {
        let req = match GetPdrRequest::decode(payload) {
            Ok(req) => req,
            Err(e) => return generate_failure_response(payload, decode_failure_code(e)),
        };

        let repository_state = self.pdr.repository_info().repository_state;
        let record = self.pdr.record(req.record_handle);

        // The part is capped by what this buffer can carry, so a requester
        // asking for more than fits gets a shorter part and a multipart
        // transfer rather than an unencodable response.
        let part = match self.transfer.next_part(
            &req,
            repository_state,
            record.as_ref(),
            max_record_data_len(payload.len()),
        ) {
            Ok(part) => part,
            Err(err) => return generate_failure_response(payload, u8::from(err)),
        };

        let resp = GetPdrResponse::from_part(req.hdr.instance_id(), &part)
            .map_err(MsgHandlerError::Codec)?;
        resp.encode(payload).map_err(MsgHandlerError::Codec)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use pldm_common::message::platform::get_pdr::{
        DATA_TRANSFER_HANDLE_NONE, GET_PDR_RESPONSE_FIXED_LEN, RECORD_HANDLE_FIRST,
        RECORD_HANDLE_NONE,
    };
    use pldm_common::message::platform::get_pdr_repository_info::{
        PdrRepositoryInfo, DATA_TRANSFER_HANDLE_TIMEOUT_NONE,
    };
    use pldm_common::message::platform::pdr_transfer::PdrRecord;
    use pldm_common::protocol::base::{PldmFailureResponse, PldmMsgType, PldmSupportedType};
    use pldm_common::protocol::platform::{
        GetPdrCompletionCode, PdrRepositoryState, PlatformTransferFlag,
        PlatformTransferOperationFlag, PldmPlatformCmd, Timestamp104,
    };

    const PAY_LOAD_BUFFER_LEN: usize = 256;
    /// Two records, so `next_record_handle` has a non-zero value to report.
    const RECORD_ONE: [u8; 10] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    const RECORD_TWO: [u8; 4] = [0xA1, 0xA2, 0xA3, 0xA4];
    const CHANGE_NUMBER: u16 = 0x0007;

    /// A two-record repository.
    struct TestProvider {
        state: PdrRepositoryState,
    }

    impl PdrProvider for TestProvider {
        fn repository_info(&self) -> PdrRepositoryInfo {
            PdrRepositoryInfo {
                repository_state: self.state,
                update_time: Timestamp104::unknown(),
                oem_update_time: Timestamp104::unknown(),
                record_count: 2,
                repository_size: (RECORD_ONE.len() + RECORD_TWO.len()) as u32,
                largest_record_size: RECORD_ONE.len() as u32,
                data_transfer_handle_timeout: DATA_TRANSFER_HANDLE_TIMEOUT_NONE,
            }
        }

        fn record(&self, handle: u32) -> Option<PdrRecord<'_>> {
            match handle {
                RECORD_HANDLE_FIRST | 1 => Some(PdrRecord {
                    record_handle: 1,
                    next_record_handle: 2,
                    record_change_number: CHANGE_NUMBER,
                    data: &RECORD_ONE,
                }),
                2 => Some(PdrRecord {
                    record_handle: 2,
                    next_record_handle: RECORD_HANDLE_NONE,
                    record_change_number: CHANGE_NUMBER,
                    data: &RECORD_TWO,
                }),
                _ => None,
            }
        }
    }

    fn provider() -> TestProvider {
        TestProvider {
            state: PdrRepositoryState::Available,
        }
    }

    fn encode_get_pdr(
        buffer: &mut [u8],
        record_handle: u32,
        data_transfer_handle: u32,
        operation: PlatformTransferOperationFlag,
        request_count: u16,
        record_change_number: u16,
    ) {
        GetPdrRequest::new(
            0x01,
            PldmMsgType::Request,
            record_handle,
            data_transfer_handle,
            operation,
            request_count,
            record_change_number,
        )
        .encode(buffer)
        .unwrap();
    }

    #[test]
    fn test_get_pdr_repository_info_reports_the_provider_fields() {
        let provider = provider();
        let ctx = PlatformContext::new(&provider);
        let mut buffer = [0u8; PAY_LOAD_BUFFER_LEN];
        GetPdrRepositoryInfoRequest::new(0x01, PldmMsgType::Request)
            .encode(&mut buffer)
            .unwrap();

        let len = ctx.get_pdr_repository_info_rsp(&mut buffer).unwrap();
        let resp = GetPdrRepositoryInfoResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(
            resp,
            GetPdrRepositoryInfoResponse::new(0x01, &provider.repository_info())
        );
    }

    #[test]
    fn test_get_pdr_walks_the_repository_to_the_terminating_handle() {
        let provider = provider();
        let mut ctx = PlatformContext::new(&provider);
        let mut buffer = [0u8; PAY_LOAD_BUFFER_LEN];

        // A requestCount past the record length keeps both records single
        // part, which is the walk a BMC performs first.
        encode_get_pdr(
            &mut buffer,
            RECORD_HANDLE_FIRST,
            DATA_TRANSFER_HANDLE_NONE,
            PlatformTransferOperationFlag::GetFirstPart,
            64,
            0,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let resp = GetPdrResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(resp.record_data, &RECORD_ONE);
        assert_eq!(
            resp.transfer_flag().unwrap(),
            PlatformTransferFlag::StartAndEnd
        );
        assert_eq!(resp.next_record_handle, 2);

        encode_get_pdr(
            &mut buffer,
            2,
            DATA_TRANSFER_HANDLE_NONE,
            PlatformTransferOperationFlag::GetFirstPart,
            64,
            0,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let resp = GetPdrResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(resp.record_data, &RECORD_TWO);
        // 0 terminates the walk, DSP0248 Table 69.
        assert_eq!(resp.next_record_handle, RECORD_HANDLE_NONE);
    }

    #[test]
    fn test_get_pdr_multipart_transfer_resumes_on_the_next_request() {
        let provider = provider();
        let mut ctx = PlatformContext::new(&provider);
        let mut buffer = [0u8; PAY_LOAD_BUFFER_LEN];

        encode_get_pdr(
            &mut buffer,
            1,
            DATA_TRANSFER_HANDLE_NONE,
            PlatformTransferOperationFlag::GetFirstPart,
            6,
            0,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let first = GetPdrResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(first.transfer_flag().unwrap(), PlatformTransferFlag::Start);
        assert_eq!(first.record_data, &RECORD_ONE[..6]);
        let handle = first.next_data_transfer_handle;
        assert_ne!(handle, DATA_TRANSFER_HANDLE_NONE);

        encode_get_pdr(
            &mut buffer,
            1,
            handle,
            PlatformTransferOperationFlag::GetNextPart,
            6,
            CHANGE_NUMBER,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let last = GetPdrResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(last.transfer_flag().unwrap(), PlatformTransferFlag::End);
        assert_eq!(last.record_data, &RECORD_ONE[6..]);
        // The CRC rides the End part alone and covers the whole record.
        assert!(last.transfer_crc.is_some());
    }

    #[test]
    fn test_get_pdr_splits_when_the_response_buffer_is_the_tighter_bound() {
        // A BMC sends a requestCount far larger than any one response, so
        // the buffer decides the split. Without that the response would not
        // encode, and the requester would get INVALID_LENGTH instead of the
        // record.
        const CHUNK: usize = 4;
        const BUFFER_LEN: usize = GET_PDR_RESPONSE_FIXED_LEN + CHUNK + 1;

        let provider = provider();
        let mut ctx = PlatformContext::new(&provider);
        let mut buffer = [0u8; BUFFER_LEN];
        let mut collected = [0u8; RECORD_ONE.len()];
        let mut filled = 0;
        let mut operation = PlatformTransferOperationFlag::GetFirstPart;
        let mut handle = DATA_TRANSFER_HANDLE_NONE;

        loop {
            encode_get_pdr(&mut buffer, 1, handle, operation, u16::MAX, CHANGE_NUMBER);
            let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
            let resp = GetPdrResponse::decode(&buffer[..len]).unwrap();
            assert!(resp.record_data.len() <= CHUNK);
            collected[filled..filled + resp.record_data.len()].copy_from_slice(resp.record_data);
            filled += resp.record_data.len();

            if resp.transfer_flag().unwrap() == PlatformTransferFlag::End {
                break;
            }
            handle = resp.next_data_transfer_handle;
            operation = PlatformTransferOperationFlag::GetNextPart;
        }

        assert_eq!(filled, RECORD_ONE.len());
        assert_eq!(collected, RECORD_ONE);
    }

    #[test]
    fn test_get_pdr_unknown_handle_answers_a_completion_code() {
        let provider = provider();
        let mut ctx = PlatformContext::new(&provider);
        let mut buffer = [0u8; PAY_LOAD_BUFFER_LEN];

        encode_get_pdr(
            &mut buffer,
            99,
            DATA_TRANSFER_HANDLE_NONE,
            PlatformTransferOperationFlag::GetFirstPart,
            64,
            0,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let resp = PldmFailureResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(
            resp,
            PldmFailureResponse::new(
                0x01,
                PldmSupportedType::Platform,
                PldmPlatformCmd::GetPdr as u8,
                GetPdrCompletionCode::InvalidRecordHandle as u8,
            )
        );
    }

    #[test]
    fn test_get_pdr_stale_transfer_handle_answers_a_completion_code() {
        let provider = provider();
        let mut ctx = PlatformContext::new(&provider);
        let mut buffer = [0u8; PAY_LOAD_BUFFER_LEN];

        encode_get_pdr(
            &mut buffer,
            1,
            DATA_TRANSFER_HANDLE_NONE,
            PlatformTransferOperationFlag::GetFirstPart,
            6,
            0,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let first = GetPdrResponse::decode(&buffer[..len]).unwrap();
        let handle = first.next_data_transfer_handle;

        encode_get_pdr(
            &mut buffer,
            1,
            handle.wrapping_add(1),
            PlatformTransferOperationFlag::GetNextPart,
            6,
            CHANGE_NUMBER,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let resp = PldmFailureResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(
            resp,
            PldmFailureResponse::new(
                0x01,
                PldmSupportedType::Platform,
                PldmPlatformCmd::GetPdr as u8,
                GetPdrCompletionCode::InvalidDataTransferHandle as u8,
            )
        );

        // The refusal keeps the transfer open, so the requester can still
        // fetch the End part with the handle it was given.
        encode_get_pdr(
            &mut buffer,
            1,
            handle,
            PlatformTransferOperationFlag::GetNextPart,
            6,
            CHANGE_NUMBER,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let last = GetPdrResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(last.transfer_flag().unwrap(), PlatformTransferFlag::End);
        assert_eq!(last.record_data, &RECORD_ONE[6..]);
    }

    #[test]
    fn test_get_pdr_reports_a_repository_being_updated() {
        let provider = TestProvider {
            state: PdrRepositoryState::UpdateInProgress,
        };
        let mut ctx = PlatformContext::new(&provider);
        let mut buffer = [0u8; PAY_LOAD_BUFFER_LEN];

        encode_get_pdr(
            &mut buffer,
            1,
            DATA_TRANSFER_HANDLE_NONE,
            PlatformTransferOperationFlag::GetFirstPart,
            64,
            0,
        );
        let len = ctx.get_pdr_rsp(&mut buffer).unwrap();
        let resp = PldmFailureResponse::decode(&buffer[..len]).unwrap();
        assert_eq!(
            resp.completion_code,
            GetPdrCompletionCode::RepositoryUpdateInProgress as u8
        );
    }
}
