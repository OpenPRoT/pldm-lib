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

//! The PDR repository interface the platform responder reads through.

use pldm_common::message::platform::get_pdr_repository_info::PdrRepositoryInfo;
use pldm_common::message::platform::pdr_transfer::PdrRecord;

/// Supplies the Platform Descriptor Records a PLDM Type 2 responder serves.
///
/// The implementation owns the storage, so this crate stays free of any
/// platform or flash dependency and can serve a build-time record table or
/// a runtime one without knowing which it holds.
pub trait PdrProvider {
    /// Describes the repository, supplying the DSP0248 Table 68 fields.
    ///
    /// `data_transfer_handle_timeout` must read `0x00`, no timeout, while
    /// this crate holds no time base: nothing expires a multipart transfer
    /// handle, so reporting an interval would promise an expiry that never
    /// happens and `TRANSFER_TIMEOUT` is never returned.
    fn repository_info(&self) -> PdrRepositoryInfo;

    /// Returns the record `handle` names, or the first record when `handle`
    /// is `RECORD_HANDLE_FIRST`.
    ///
    /// `None` means the repository holds no such record, which the responder
    /// answers with `INVALID_RECORD_HANDLE`.
    fn record(&self, handle: u32) -> Option<PdrRecord<'_>>;
}
