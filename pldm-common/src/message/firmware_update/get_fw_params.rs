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

use crate::codec::{PldmCodec, PldmCodecError};
use crate::protocol::base::{
    InstanceId, PldmMsgHeader, PldmMsgType, PldmSupportedType, PLDM_MSG_HEADER_LEN,
};
use crate::protocol::firmware_update::{
    ComponentParameterEntry, FirmwareDeviceCapability, FwUpdateCmd, PldmFirmwareString,
    MAX_COMPONENT_COUNT, PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN,
};
use zerocopy::{FromBytes, Immutable, IntoBytes};

#[derive(Debug, Clone, FromBytes, IntoBytes, Immutable, PartialEq)]
#[repr(C, packed)]
pub struct GetFirmwareParametersRequest {
    pub hdr: PldmMsgHeader<[u8; PLDM_MSG_HEADER_LEN]>,
}

impl GetFirmwareParametersRequest {
    pub fn new(instance_id: InstanceId, message_type: PldmMsgType) -> Self {
        GetFirmwareParametersRequest {
            hdr: PldmMsgHeader::new(
                instance_id,
                message_type,
                PldmSupportedType::FwUpdate,
                FwUpdateCmd::GetFirmwareParameters as u8,
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, FromBytes, IntoBytes, Immutable)]
#[repr(C, packed)]
pub struct FirmwareParamFixed {
    pub capabilities_during_update: FirmwareDeviceCapability,
    pub comp_count: u16,
    pub active_comp_image_set_ver_str_type: u8,
    pub active_comp_image_set_ver_str_len: u8,
    pub pending_comp_image_set_ver_str_type: u8,
    pub pending_comp_image_set_ver_str_len: u8,
}

impl Default for FirmwareParamFixed {
    fn default() -> Self {
        FirmwareParamFixed {
            capabilities_during_update: FirmwareDeviceCapability(0),
            comp_count: 0,
            active_comp_image_set_ver_str_type: 0,
            active_comp_image_set_ver_str_len: 0,
            pending_comp_image_set_ver_str_type: 0,
            pending_comp_image_set_ver_str_len: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
#[repr(C)]
pub struct FirmwareParameters {
    pub params_fixed: FirmwareParamFixed,
    pub active_comp_image_set_ver_str: [u8; PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN],
    pub pending_comp_image_set_ver_str: Option<[u8; PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN]>,
    pub comp_param_table: [ComponentParameterEntry; MAX_COMPONENT_COUNT],
}

impl FirmwareParameters {
    pub fn new(
        capabilities_during_update: FirmwareDeviceCapability,
        comp_count: u16,
        active_comp_image_set_version: &PldmFirmwareString,
        pending_comp_image_set_version: &PldmFirmwareString,
        comp_param_table: &[ComponentParameterEntry],
    ) -> Self {
        FirmwareParameters {
            params_fixed: FirmwareParamFixed {
                capabilities_during_update,
                comp_count,
                active_comp_image_set_ver_str_type: active_comp_image_set_version.str_type,
                active_comp_image_set_ver_str_len: active_comp_image_set_version.str_len,
                pending_comp_image_set_ver_str_type: pending_comp_image_set_version.str_type,
                pending_comp_image_set_ver_str_len: pending_comp_image_set_version.str_len,
            },
            pending_comp_image_set_ver_str: if pending_comp_image_set_version.str_len > 0 {
                let mut arr = [0u8; PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN];
                let len = pending_comp_image_set_version.str_data.len();
                arr[..len].copy_from_slice(&pending_comp_image_set_version.str_data);
                Some(arr)
            } else {
                None
            },
            active_comp_image_set_ver_str: {
                let mut arr = [0u8; PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN];
                let len = active_comp_image_set_version.str_data.len();
                arr[..len].copy_from_slice(&active_comp_image_set_version.str_data);
                arr
            },
            comp_param_table: {
                let count = comp_param_table.len().min(MAX_COMPONENT_COUNT);
                core::array::from_fn(|i| {
                    if i < count {
                        comp_param_table[i].clone()
                    } else {
                        ComponentParameterEntry::default()
                    }
                })
            },
        }
    }

    fn codec_size_in_bytes(&self) -> usize {
        let mut bytes = core::mem::size_of::<FirmwareParamFixed>();
        if self.pending_comp_image_set_ver_str.is_some() {
            bytes += self.params_fixed.pending_comp_image_set_ver_str_len as usize;
        }
        bytes += self.params_fixed.active_comp_image_set_ver_str_len as usize;

        for entry in self
            .comp_param_table
            .iter()
            .take(self.params_fixed.comp_count as usize)
        {
            bytes += entry.codec_size_in_bytes();
        }
        bytes
    }
}

impl PldmCodec for FirmwareParameters {
    fn encode(&self, buffer: &mut [u8]) -> Result<usize, PldmCodecError> {
        let mut offset = 0;
        if buffer.len() < self.codec_size_in_bytes() {
            return Err(PldmCodecError::BufferTooShort);
        }
        self.params_fixed
            .write_to(&mut buffer[offset..offset + core::mem::size_of::<FirmwareParamFixed>()])
            .unwrap();

        offset += core::mem::size_of::<FirmwareParamFixed>();

        let len = self.params_fixed.active_comp_image_set_ver_str_len as usize;
        buffer[offset..offset + len].copy_from_slice(&self.active_comp_image_set_ver_str[..len]);
        offset += len;

        if let Some(pending_comp_image_set_ver_str) = &self.pending_comp_image_set_ver_str {
            let len = self.params_fixed.pending_comp_image_set_ver_str_len as usize;
            buffer[offset..offset + len].copy_from_slice(&pending_comp_image_set_ver_str[..len]);
            offset += len;
        }

        // Like decode, reject a count the table cannot hold.
        let entries = self
            .comp_param_table
            .get(..self.params_fixed.comp_count as usize)
            .ok_or(PldmCodecError::InvalidData)?;
        for entry in entries {
            let bytes = entry.encode(&mut buffer[offset..])?;
            offset += bytes;
        }

        Ok(offset)
    }

    fn decode(buffer: &[u8]) -> Result<Self, PldmCodecError> {
        let mut offset = 0;

        let params_fixed = FirmwareParamFixed::read_from_bytes(
            buffer
                .get(offset..offset + core::mem::size_of::<FirmwareParamFixed>())
                .ok_or(PldmCodecError::BufferTooShort)?,
        )
        .unwrap();
        offset += core::mem::size_of::<FirmwareParamFixed>();

        let mut active_comp_image_set_ver_str = [0u8; PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN];
        let len = params_fixed.active_comp_image_set_ver_str_len as usize;
        if len > PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN {
            return Err(PldmCodecError::InvalidData);
        }
        active_comp_image_set_ver_str[..len].copy_from_slice(
            buffer
                .get(offset..offset + len)
                .ok_or(PldmCodecError::BufferTooShort)?,
        );

        offset += len;

        let pending_comp_image_set_ver_str = if params_fixed.pending_comp_image_set_ver_str_len > 0
        {
            let mut arr = [0u8; PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN];
            let len = params_fixed.pending_comp_image_set_ver_str_len as usize;
            if len > PLDM_FWUP_IMAGE_SET_VER_STR_MAX_LEN {
                return Err(PldmCodecError::InvalidData);
            }
            arr[..len].copy_from_slice(
                buffer
                    .get(offset..offset + len)
                    .ok_or(PldmCodecError::BufferTooShort)?,
            );
            Some(arr)
        } else {
            None
        };
        offset += params_fixed.pending_comp_image_set_ver_str_len as usize;

        let comp_count = params_fixed.comp_count as usize;
        if comp_count > MAX_COMPONENT_COUNT {
            return Err(PldmCodecError::InvalidData);
        }
        let mut comp_param_table: [ComponentParameterEntry; MAX_COMPONENT_COUNT] =
            core::array::from_fn(|_| ComponentParameterEntry::default());
        for entry in comp_param_table.iter_mut().take(comp_count) {
            *entry = ComponentParameterEntry::decode(
                buffer.get(offset..).ok_or(PldmCodecError::BufferTooShort)?,
            )?;
            offset += entry.codec_size_in_bytes();
        }

        Ok(FirmwareParameters {
            params_fixed,
            active_comp_image_set_ver_str,
            pending_comp_image_set_ver_str,
            comp_param_table,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
#[repr(C)]
pub struct GetFirmwareParametersResponse {
    pub hdr: PldmMsgHeader<[u8; PLDM_MSG_HEADER_LEN]>,
    pub completion_code: u8,
    pub parms: FirmwareParameters,
}

impl GetFirmwareParametersResponse {
    pub fn new(instance_id: InstanceId, completion_code: u8, parms: &FirmwareParameters) -> Self {
        GetFirmwareParametersResponse {
            hdr: PldmMsgHeader::new(
                instance_id,
                PldmMsgType::Response,
                PldmSupportedType::FwUpdate,
                FwUpdateCmd::GetFirmwareParameters as u8,
            ),
            completion_code,
            parms: parms.clone(),
        }
    }

    // Calculate the size of the response in bytes for encoding
    pub fn codec_size_in_bytes(&self) -> usize {
        let mut bytes = 0;
        bytes +=
            PLDM_MSG_HEADER_LEN + core::mem::size_of::<u8>() + self.parms.codec_size_in_bytes();
        bytes
    }
}

impl PldmCodec for GetFirmwareParametersResponse {
    fn encode(&self, buffer: &mut [u8]) -> Result<usize, PldmCodecError> {
        let mut offset = 0;
        if buffer.len() < self.codec_size_in_bytes() {
            return Err(PldmCodecError::BufferTooShort);
        }
        self.hdr
            .write_to(&mut buffer[offset..offset + PLDM_MSG_HEADER_LEN])
            .unwrap();
        offset += PLDM_MSG_HEADER_LEN;

        self.completion_code
            .write_to(&mut buffer[offset..offset + core::mem::size_of::<u8>()])
            .unwrap();
        offset += core::mem::size_of::<u8>();

        let bytes = self.parms.encode(&mut buffer[offset..])?;
        Ok(offset + bytes)
    }

    fn decode(buffer: &[u8]) -> Result<Self, PldmCodecError> {
        let mut offset = 0;

        let hdr = PldmMsgHeader::read_from_bytes(
            buffer
                .get(offset..offset + PLDM_MSG_HEADER_LEN)
                .ok_or(PldmCodecError::BufferTooShort)?,
        )
        .unwrap();

        offset += PLDM_MSG_HEADER_LEN;
        let completion_code = u8::read_from_bytes(
            buffer
                .get(offset..offset + core::mem::size_of::<u8>())
                .ok_or(PldmCodecError::BufferTooShort)?,
        )
        .unwrap();
        offset += core::mem::size_of::<u8>();

        let parms = FirmwareParameters::decode(&buffer[offset..])?;
        Ok(GetFirmwareParametersResponse {
            hdr,
            completion_code,
            parms,
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;

    use crate::protocol::firmware_update::{
        ComponentActivationMethods, ComponentCapability, ComponentClassification,
        FirmwareDeviceCapability, PldmFirmwareString, PldmFirmwareVersion,
    };

    fn construct_firmware_params() -> FirmwareParameters {
        // Construct firmware params
        let active_firmware_string = PldmFirmwareString::new("ASCII", "mcu-runtime-1.0").unwrap();
        let active_firmware_version =
            PldmFirmwareVersion::new(0x12345678, &active_firmware_string, Some("20250210"));
        let pending_firmware_string = PldmFirmwareString::new("ASCII", "mcu-runtime-1.5").unwrap();
        let pending_firmware_version =
            PldmFirmwareVersion::new(0x87654321, &pending_firmware_string, Some("20250213"));
        let comp_activation_methods = ComponentActivationMethods(0x0001);
        let capabilities_during_update = FirmwareDeviceCapability(0x0010);
        let component_capabilities = ComponentCapability(0x0018);
        let component_parameter_entry = ComponentParameterEntry::new(
            ComponentClassification::Firmware,
            0x0001,
            0x01,
            &active_firmware_version,
            &pending_firmware_version,
            comp_activation_methods,
            component_capabilities,
        );

        const COMP_COUNT: usize = 8;
        let comp_param_table: [ComponentParameterEntry; COMP_COUNT] =
            core::array::from_fn(|_| component_parameter_entry.clone());
        FirmwareParameters::new(
            capabilities_during_update,
            COMP_COUNT as u16,
            &active_firmware_string,
            &pending_firmware_string,
            &comp_param_table,
        )
    }

    #[test]
    fn test_get_firmware_parameters_request_codec() {
        let request = GetFirmwareParametersRequest::new(0, PldmMsgType::Request);
        let mut buffer = [0u8; PLDM_MSG_HEADER_LEN];
        request.encode(&mut buffer).unwrap();

        let decoded_request = GetFirmwareParametersRequest::decode(&buffer).unwrap();
        assert_eq!(request, decoded_request);

        // Test buffer too short error
        let mut buffer = [0u8; PLDM_MSG_HEADER_LEN - 1];
        assert_eq!(
            request.encode(&mut buffer).unwrap_err(),
            PldmCodecError::BufferTooShort
        );

        assert_eq!(
            GetFirmwareParametersRequest::decode(&buffer).unwrap_err(),
            PldmCodecError::BufferTooShort
        );
    }

    #[test]
    fn test_get_firmware_parameters_codec() {
        let firmware_parameters = construct_firmware_params();
        let mut buffer = [0u8; 1024];
        let size = firmware_parameters.encode(&mut buffer).unwrap();
        assert_eq!(size, firmware_parameters.codec_size_in_bytes());

        let decoded_firmware_parameters = FirmwareParameters::decode(&buffer[..size]).unwrap();
        assert_eq!(firmware_parameters, decoded_firmware_parameters);

        // Test buffer too short error
        let mut short_buffer = [0u8; 1];
        assert_eq!(
            firmware_parameters.encode(&mut short_buffer).unwrap_err(),
            PldmCodecError::BufferTooShort
        );

        assert_eq!(
            FirmwareParameters::decode(&short_buffer).unwrap_err(),
            PldmCodecError::BufferTooShort
        );
    }

    #[test]
    fn test_get_firmware_parameters_encode_rejects_oversized_comp_count() {
        let mut firmware_parameters = construct_firmware_params();
        firmware_parameters.params_fixed.comp_count = MAX_COMPONENT_COUNT as u16 + 1;
        let mut buffer = [0u8; 1024];
        assert_eq!(
            firmware_parameters.encode(&mut buffer).unwrap_err(),
            PldmCodecError::InvalidData
        );
    }

    #[test]
    fn test_get_firmware_parameters_response_codec() {
        let firmware_parameters = construct_firmware_params();
        let response = GetFirmwareParametersResponse::new(0, 0, &firmware_parameters);
        let mut buffer = [0u8; 1024];
        let size = response.encode(&mut buffer).unwrap();
        assert_eq!(size, response.codec_size_in_bytes());

        let decoded_response = GetFirmwareParametersResponse::decode(&buffer[..size]).unwrap();
        assert_eq!(response, decoded_response);

        // Test buffer too short error
        let mut short_buffer = [0u8; 1];
        assert_eq!(
            response.encode(&mut short_buffer).unwrap_err(),
            PldmCodecError::BufferTooShort
        );

        assert_eq!(
            GetFirmwareParametersResponse::decode(&short_buffer).unwrap_err(),
            PldmCodecError::BufferTooShort
        );
    }
}
