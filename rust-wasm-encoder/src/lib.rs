use wasm_bindgen::prelude::*;
use wasm_bindgen::Clamped;
use web_sys::ImageData;
use std::collections::VecDeque;

const INTRA_PRED_DC: u8 = 2;

const RTP_VERSION: u8 = 2;
const RTP_PAYLOAD_TYPE_H264: u8 = 96;
const RTP_PAYLOAD_TYPE_AUDIO: u8 = 97;
const RTP_PAYLOAD_TYPE_FEC: u8 = 98;
const RTP_PAYLOAD_TYPE_RTCP: u8 = 200;
const RTP_SSRC_VIDEO: u32 = 0x12345678;
const RTP_SSRC_AUDIO: u32 = 0x87654321;
const RTP_SSRC_FEC: u32 = 0xABCDEF01;

const FEC_WINDOW_SIZE: usize = 4;
const MAX_RETRANSMIT_BUFFER: usize = 60;

fn json_escape(s: &str) -> String {
    let mut result = String::new();
    for c in s.chars() {
        match c {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            c if c < ' ' => result.push_str(&format!("\\u{:04x}", c as u32)),
            c => result.push(c),
        }
    }
    result
}

fn base64_encode(data: &[u8]) -> String {
    const CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let b1 = data[i];
        let b2 = if i + 1 < data.len() { data[i + 1] } else { 0 };
        let b3 = if i + 2 < data.len() { data[i + 2] } else { 0 };
        
        result.push(CHARSET[((b1 >> 2) & 0x3F) as usize]);
        result.push(CHARSET[(((b1 & 0x03) << 4) | ((b2 >> 4) & 0x0F)) as usize]);
        
        if i + 1 < data.len() {
            result.push(CHARSET[(((b2 & 0x0F) << 2) | ((b3 >> 6) & 0x03)) as usize]);
        } else {
            result.push(b'=');
        }
        
        if i + 2 < data.len() {
            result.push(CHARSET[(b3 & 0x3F) as usize]);
        } else {
            result.push(b'=');
        }
        
        i += 3;
    }
    String::from_utf8(result).unwrap_or_default()
}

fn float_to_json(f: f64) -> String {
    if f.is_nan() {
        "0".to_string()
    } else if f.is_infinite() {
        if f > 0.0 { "1e308".to_string() } else { "-1e308".to_string() }
    } else {
        format!("{}", f)
    }
}

#[derive(Clone, Copy)]
struct Macroblock {
    y: [[i32; 16]; 16],
    u: [[i32; 8]; 8],
    v: [[i32; 8]; 8],
}

#[derive(Clone)]
struct RtpPacket {
    sequence_number: u16,
    timestamp: u32,
    ssrc: u32,
    payload_type: u8,
    marker: bool,
    payload: Vec<u8>,
    is_keyframe: bool,
}

#[wasm_bindgen]
pub struct H264Encoder {
    width: u32,
    height: u32,
    mb_width: usize,
    mb_height: usize,
    frame_num: u32,
    y_buffer: Vec<u8>,
    u_buffer: Vec<u8>,
    v_buffer: Vec<u8>,
    bitstream: Vec<u8>,
    video_seq: u16,
    audio_seq: u16,
    fec_seq: u16,
    base_timestamp: u64,
    fec_buffer: VecDeque<RtpPacket>,
    retransmit_buffer: VecDeque<RtpPacket>,
    last_frame_bytes: Vec<u8>,
    keyframe_interval: u32,
}

#[wasm_bindgen]
impl H264Encoder {
    #[wasm_bindgen(constructor)]
    pub fn new(width: u32, height: u32) -> Result<H264Encoder, JsValue> {
        if width % 16 != 0 || height % 16 != 0 {
            return Err(JsValue::from_str(
                "Width and height must be multiples of 16 for macroblock alignment"
            ));
        }

        let mb_width = (width / 16) as usize;
        let mb_height = (height / 16) as usize;

        let y_size = (width * height) as usize;
        let uv_size = (width * height / 4) as usize;

        Ok(H264Encoder {
            width,
            height,
            mb_width,
            mb_height,
            frame_num: 0,
            y_buffer: vec![0; y_size],
            u_buffer: vec![0; uv_size],
            v_buffer: vec![0; uv_size],
            bitstream: Vec::new(),
            video_seq: 0,
            audio_seq: 0,
            fec_seq: 0,
            base_timestamp: Self::get_timestamp_ms(),
            fec_buffer: VecDeque::new(),
            retransmit_buffer: VecDeque::new(),
            last_frame_bytes: Vec::new(),
            keyframe_interval: 30,
        })
    }

    fn get_timestamp_ms() -> u64 {
        use web_sys::window;
        window()
            .map(|w| w.performance().map(|p| p.now()).unwrap_or(0.0))
            .unwrap_or(0.0) as u64
    }

    pub fn encode_rgba_with_timestamp(&mut self, rgba_data: &[u8], timestamp_ms: f64) -> Result<Vec<u8>, JsValue> {
        self.rgba_to_yuv420(rgba_data);
        
        let is_keyframe = self.frame_num % self.keyframe_interval == 0;
        
        self.bitstream.clear();
        
        if is_keyframe {
            self.write_sps();
            self.write_pps();
        }
        
        self.write_slice_header();
        self.encode_macroblocks();
        
        self.frame_num += 1;
        
        let h264_data = self.bitstream.clone();
        let rtp_timestamp = (timestamp_ms * 90.0) as u32;
        
        let packets = self.packetize_h264_to_rtp(&h264_data, rtp_timestamp, is_keyframe);
        
        let mut output = Vec::new();
        
        for packet in &packets {
            let serialized = Self::serialize_rtp_packet(packet);
            output.extend_from_slice(&serialized);
            
            self.retransmit_buffer.push_back(packet.clone());
            if self.retransmit_buffer.len() > MAX_RETRANSMIT_BUFFER {
                self.retransmit_buffer.pop_front();
            }
            
            self.fec_buffer.push_back(packet.clone());
        }
        
        if self.fec_buffer.len() >= FEC_WINDOW_SIZE {
            if let Some(fec_packet) = self.generate_fec_packet() {
                let fec_serialized = Self::serialize_rtp_packet(&fec_packet);
                output.extend_from_slice(&fec_serialized);
                
                for _ in 0..FEC_WINDOW_SIZE {
                    self.fec_buffer.pop_front();
                }
            }
        }
        
        self.last_frame_bytes = h264_data;
        
        Ok(output)
    }

    pub fn encode_rgba(&mut self, rgba_data: &[u8]) -> Result<Vec<u8>, JsValue> {
        let timestamp = Self::get_timestamp_ms() as f64;
        self.encode_rgba_with_timestamp(rgba_data, timestamp)
    }

    pub fn encode_audio(&mut self, pcm_data: &[f32], timestamp_ms: f64) -> Result<Vec<u8>, JsValue> {
        let mut encoded_audio = Vec::new();
        
        encoded_audio.push(0x01);
        encoded_audio.push(0x00);
        
        let sample_count = pcm_data.len() as u16;
        encoded_audio.extend_from_slice(&sample_count.to_be_bytes());
        
        let mut rms = 0.0;
        for &sample in pcm_data {
            rms += sample * sample;
            let pcm_val = (sample * 32767.0).clamp(-32768.0, 32767.0) as i16;
            encoded_audio.extend_from_slice(&pcm_val.to_be_bytes());
        }
        rms = (rms / pcm_data.len() as f32).sqrt();
        
        let rms_bytes = (rms * 32767.0).clamp(0.0, 65535.0) as u16;
        encoded_audio.extend_from_slice(&rms_bytes.to_be_bytes());
        
        let rtp_timestamp = (timestamp_ms * 48.0) as u32;
        
        let packet = RtpPacket {
            sequence_number: self.audio_seq,
            timestamp: rtp_timestamp,
            ssrc: RTP_SSRC_AUDIO,
            payload_type: RTP_PAYLOAD_TYPE_AUDIO,
            marker: true,
            payload: encoded_audio,
            is_keyframe: false,
        };
        
        self.audio_seq = self.audio_seq.wrapping_add(1);
        
        Ok(Self::serialize_rtp_packet(&packet))
    }

    pub fn handle_nack(&mut self, lost_seq_numbers: &[u16]) -> Result<Vec<u8>, JsValue> {
        let mut retransmit = Vec::new();
        
        for &seq in lost_seq_numbers {
            if let Some(packet) = self.retransmit_buffer.iter().find(|p| p.sequence_number == seq) {
                let mut packet_copy = packet.clone();
                packet_copy.payload.insert(0, 0xFF);
                packet_copy.payload.insert(0, (seq >> 8) as u8);
                packet_copy.payload.insert(0, seq as u8);
                
                let serialized = Self::serialize_rtp_packet(&packet_copy);
                retransmit.extend_from_slice(&serialized);
            }
        }
        
        Ok(retransmit)
    }

    pub fn request_keyframe(&mut self) -> Result<Vec<u8>, JsValue> {
        self.frame_num = self.keyframe_interval;
        Ok(Vec::new())
    }

    pub fn set_keyframe_interval(&mut self, interval: u32) {
        self.keyframe_interval = interval;
    }

    fn packetize_h264_to_rtp(&mut self, h264_data: &[u8], timestamp: u32, is_keyframe: bool) -> Vec<RtpPacket> {
        let mut packets = Vec::new();
        let max_payload_size = 1200;
        
        let nals = self.split_h264_into_nalus(h264_data);
        
        for (nal_idx, nal) in nals.iter().enumerate() {
            if nal.len() <= max_payload_size {
                let packet = RtpPacket {
                    sequence_number: self.video_seq,
                    timestamp,
                    ssrc: RTP_SSRC_VIDEO,
                    payload_type: RTP_PAYLOAD_TYPE_H264,
                    marker: nal_idx == nals.len() - 1,
                    payload: nal.clone(),
                    is_keyframe,
                };
                self.video_seq = self.video_seq.wrapping_add(1);
                packets.push(packet);
            } else {
                let fu_indicator = (nal[0] & 0xE0) | 28;
                let fu_header_start = 0x80 | (nal[0] & 0x1F);
                let fu_header_mid = nal[0] & 0x1F;
                let fu_header_end = 0x40 | (nal[0] & 0x1F);
                
                let mut offset = 1;
                let mut is_first = true;
                
                while offset < nal.len() {
                    let remaining = nal.len() - offset;
                    let chunk_size = remaining.min(max_payload_size - 2);
                    
                    let mut payload = Vec::with_capacity(chunk_size + 2);
                    payload.push(fu_indicator);
                    
                    if is_first {
                        payload.push(fu_header_start);
                        is_first = false;
                    } else if offset + chunk_size >= nal.len() {
                        payload.push(fu_header_end);
                    } else {
                        payload.push(fu_header_mid);
                    }
                    
                    payload.extend_from_slice(&nal[offset..offset + chunk_size]);
                    
                    let is_last = nal_idx == nals.len() - 1 && offset + chunk_size >= nal.len();
                    
                    let packet = RtpPacket {
                        sequence_number: self.video_seq,
                        timestamp,
                        ssrc: RTP_SSRC_VIDEO,
                        payload_type: RTP_PAYLOAD_TYPE_H264,
                        marker: is_last,
                        payload,
                        is_keyframe,
                    };
                    
                    self.video_seq = self.video_seq.wrapping_add(1);
                    packets.push(packet);
                    
                    offset += chunk_size;
                }
            }
        }
        
        packets
    }

    fn split_h264_into_nalus(&self, data: &[u8]) -> Vec<Vec<u8>> {
        let mut nalus = Vec::new();
        let mut i = 0;
        
        while i < data.len() {
            if i + 3 < data.len() && data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01 {
                let start = i + 3;
                let mut end = start;
                
                while end + 3 < data.len() {
                    if data[end] == 0x00 && data[end + 1] == 0x00 && data[end + 2] == 0x01 {
                        break;
                    }
                    end += 1;
                }
                
                if end > start {
                    nalus.push(data[start..end].to_vec());
                }
                
                i = end;
            } else if i + 4 < data.len() && data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                let start = i + 4;
                let mut end = start;
                
                while end + 4 < data.len() {
                    if data[end] == 0x00 && data[end + 1] == 0x00 && data[end + 2] == 0x00 && data[end + 3] == 0x01 {
                        break;
                    }
                    end += 1;
                }
                
                if end > start {
                    nalus.push(data[start..end].to_vec());
                }
                
                i = end;
            } else {
                i += 1;
            }
        }
        
        nalus
    }

    fn generate_fec_packet(&mut self) -> Option<RtpPacket> {
        if self.fec_buffer.len() < 2 {
            return None;
        }
        
        let mut max_len = 0;
        let mut base_seq = u16::MAX;
        let mut timestamp = 0;
        
        for packet in &self.fec_buffer {
            max_len = max_len.max(packet.payload.len());
            base_seq = base_seq.min(packet.sequence_number);
            timestamp = timestamp.max(packet.timestamp);
        }
        
        let mut xor_payload = vec![0u8; max_len];
        
        for packet in &self.fec_buffer {
            for (i, &byte) in packet.payload.iter().enumerate() {
                xor_payload[i] ^= byte;
            }
        }
        
        let mut fec_payload = Vec::new();
        fec_payload.push((base_seq >> 8) as u8);
        fec_payload.push((base_seq & 0xFF) as u8);
        fec_payload.push(self.fec_buffer.len() as u8);
        fec_payload.extend_from_slice(&xor_payload);
        
        let packet = RtpPacket {
            sequence_number: self.fec_seq,
            timestamp,
            ssrc: RTP_SSRC_FEC,
            payload_type: RTP_PAYLOAD_TYPE_FEC,
            marker: true,
            payload: fec_payload,
            is_keyframe: false,
        };
        
        self.fec_seq = self.fec_seq.wrapping_add(1);
        
        Some(packet)
    }

    fn serialize_rtp_packet(packet: &RtpPacket) -> Vec<u8> {
        let mut output = Vec::new();
        
        output.push(0x01);
        output.push(packet.payload_type);
        
        output.extend_from_slice(&packet.sequence_number.to_be_bytes());
        output.extend_from_slice(&packet.timestamp.to_be_bytes());
        output.extend_from_slice(&packet.ssrc.to_be_bytes());
        
        output.push(if packet.marker { 1 } else { 0 });
        output.push(if packet.is_keyframe { 1 } else { 0 });
        
        output.extend_from_slice(&(packet.payload.len() as u32).to_be_bytes());
        output.extend_from_slice(&packet.payload);
        
        output
    }

    fn write_nal_start_code(&mut self) {
        self.bitstream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    }

    fn write_sps(&mut self) {
        self.write_nal_start_code();
        
        let profile_idc = 66;
        let constraint_set0_flag = 1;
        let constraint_set1_flag = 1;
        let constraint_set2_flag = 0;
        let level_idc = 30;
        let seq_parameter_set_id = 0;
        let log2_max_frame_num_minus4 = 0;
        let pic_order_cnt_type = 0;
        let log2_max_pic_order_cnt_lsb_minus4 = 0;
        let num_ref_frames = 1;
        let gaps_in_frame_num_value_allowed_flag = 0;
        let pic_width_in_mbs_minus1 = self.mb_width as u32 - 1;
        let pic_height_in_map_units_minus1 = self.mb_height as u32 - 1;
        let frame_mbs_only_flag = 1;
        let direct_8x8_inference_flag = 1;
        let frame_cropping_flag = 0;
        let vui_parameters_present_flag = 1;

        let mut byte = 0u8;
        byte |= 0x00 << 7;
        byte |= 0b111 << 5;
        byte |= 7 & 0x1F;
        self.bitstream.push(byte);

        self.bitstream.push(profile_idc);
        byte = 0;
        byte |= (constraint_set0_flag as u8) << 7;
        byte |= (constraint_set1_flag as u8) << 6;
        byte |= (constraint_set2_flag as u8) << 5;
        self.bitstream.push(byte);
        self.bitstream.push(level_idc);

        self.write_ue_golomb(seq_parameter_set_id);
        self.write_ue_golomb(log2_max_frame_num_minus4);
        self.write_ue_golomb(pic_order_cnt_type);
        self.write_ue_golomb(log2_max_pic_order_cnt_lsb_minus4);
        self.write_ue_golomb(num_ref_frames);

        self.write_bits(gaps_in_frame_num_value_allowed_flag as u32, 1);
        self.write_ue_golomb(pic_width_in_mbs_minus1);
        self.write_ue_golomb(pic_height_in_map_units_minus1);
        self.write_bits(frame_mbs_only_flag as u32, 1);
        self.write_bits(direct_8x8_inference_flag as u32, 1);
        self.write_bits(frame_cropping_flag as u32, 1);
        self.write_bits(vui_parameters_present_flag as u32, 1);

        if vui_parameters_present_flag == 1 {
            self.write_ue_golomb(2);
            self.write_bits(1, 1);
            self.write_bits(1, 1);
            self.write_ue_golomb(90000);
            self.write_ue_golomb(1);
            self.write_bits(1, 1);
        }

        self.byte_align();
    }

    fn write_pps(&mut self) {
        self.write_nal_start_code();

        let mut byte = 0u8;
        byte |= 0x00 << 7;
        byte |= 0b111 << 5;
        byte |= 8 & 0x1F;
        self.bitstream.push(byte);

        let pic_parameter_set_id = 0;
        let seq_parameter_set_id = 0;
        let entropy_coding_mode_flag = 0;
        let bottom_field_pic_order_in_frame_present_flag = 0;
        let num_slice_groups_minus1 = 0;
        let num_ref_idx_l0_default_active_minus1 = 0;
        let num_ref_idx_l1_default_active_minus1 = 0;
        let weighted_pred_flag = 0;
        let weighted_bipred_idc = 0;
        let pic_init_qp_minus26 = 0;
        let pic_init_qs_minus26 = 0;
        let chroma_qp_index_offset = 0;
        let deblocking_filter_control_present_flag = 1;
        let constrained_intra_pred_flag = 0;
        let redundant_pic_cnt_present_flag = 0;

        self.write_ue_golomb(pic_parameter_set_id);
        self.write_ue_golomb(seq_parameter_set_id);
        self.write_bits(entropy_coding_mode_flag as u32, 1);
        self.write_bits(bottom_field_pic_order_in_frame_present_flag as u32, 1);
        self.write_ue_golomb(num_slice_groups_minus1);
        self.write_ue_golomb(num_ref_idx_l0_default_active_minus1);
        self.write_ue_golomb(num_ref_idx_l1_default_active_minus1);
        self.write_bits(weighted_pred_flag as u32, 1);
        self.write_bits(weighted_bipred_idc as u32, 2);
        self.write_se_golomb(pic_init_qp_minus26);
        self.write_se_golomb(pic_init_qs_minus26);
        self.write_se_golomb(chroma_qp_index_offset);
        self.write_bits(deblocking_filter_control_present_flag as u32, 1);
        self.write_bits(constrained_intra_pred_flag as u32, 1);
        self.write_bits(redundant_pic_cnt_present_flag as u32, 1);

        self.byte_align();
    }

    fn write_slice_header(&mut self) {
        self.write_nal_start_code();

        let is_keyframe = self.frame_num % self.keyframe_interval == 0;
        let nal_ref_idc = if is_keyframe { 3 } else { 2 };
        let mut byte = 0u8;
        byte |= 0x00 << 7;
        byte |= (nal_ref_idc & 0x3) << 5;
        byte |= if is_keyframe { 5 } else { 1 } & 0x1F;
        self.bitstream.push(byte);

        let first_mb_in_slice = 0;
        let slice_type = if is_keyframe { 2 } else { 5 };
        let pic_parameter_set_id = 0;
        let frame_num = self.frame_num % 32;
        let idr_pic_id = if is_keyframe { self.frame_num / self.keyframe_interval } else { 0 };

        self.write_ue_golomb(first_mb_in_slice);
        self.write_ue_golomb(slice_type);
        self.write_ue_golomb(pic_parameter_set_id);
        self.write_bits(frame_num, 5);
        
        if is_keyframe {
            self.write_ue_golomb(idr_pic_id);
        }

        self.byte_align();
    }

    fn encode_macroblocks(&mut self) {
        let qp: i32 = 26;

        for mb_y in 0..self.mb_height {
            for mb_x in 0..self.mb_width {
                let mb = self.read_macroblock(mb_x, mb_y);

                self.write_ue_golomb(25);
                self.write_bits(0, 1);

                self.write_ue_golomb(0);
                self.write_ue_golomb((qp - 26) as u32);

                self.encode_intra_macroblock(&mb, mb_x, mb_y, qp);

                self.write_bits(0, 1);
                self.write_ue_golomb(0);
            }
        }

        self.byte_align();
    }

    fn encode_intra_macroblock(&mut self, mb: &Macroblock, mb_x: usize, mb_y: usize, qp: i32) {
        self.write_bits(INTRA_PRED_DC as u32, 2);

        for block_y in 0..4 {
            for block_x in 0..4 {
                let mut block = [[0i32; 4]; 4];
                for y in 0..4 {
                    for x in 0..4 {
                        let px = block_x * 4 + x;
                        let py = block_y * 4 + y;
                        block[y][x] = mb.y[py][px] - 128;
                    }
                }

                let dc_pred = self.get_dc_prediction(mb_x, mb_y, block_x, block_y, 16);
                for y in 0..4 {
                    for x in 0..4 {
                        block[y][x] -= dc_pred;
                    }
                }

                self.hadamard_transform_dc(&mut block);
                self.quantize_block(&mut block, qp, true);
                self.write_block_coeffs(&block, 16);
            }
        }

        self.encode_chroma_block(&mb.u, mb_x, mb_y, qp, 0);
        self.encode_chroma_block(&mb.v, mb_x, mb_y, qp, 1);
    }

    fn encode_chroma_block(&mut self, chroma: &[[i32; 8]; 8], mb_x: usize, mb_y: usize, qp: i32, _chroma_idc: usize) {
        for block_y in 0..2 {
            for block_x in 0..2 {
                let mut block = [[0i32; 4]; 4];
                for y in 0..4 {
                    for x in 0..4 {
                        let px = block_x * 4 + x;
                        let py = block_y * 4 + y;
                        block[y][x] = chroma[py][px] - 128;
                    }
                }

                let dc_pred = self.get_chroma_dc_prediction(mb_x, mb_y, block_x, block_y);
                for y in 0..4 {
                    for x in 0..4 {
                        block[y][x] -= dc_pred;
                    }
                }

                self.hadamard_transform_dc(&mut block);
                self.quantize_block(&mut block, qp, true);
                self.write_block_coeffs(&block, 15);
            }
        }
    }

    fn get_dc_prediction(&self, mb_x: usize, mb_y: usize, block_x: usize, block_y: usize, _size: usize) -> i32 {
        let left_available = block_x > 0 || mb_x > 0;
        let top_available = block_y > 0 || mb_y > 0;

        let mut sum = 0i32;
        let mut count = 0;

        if left_available {
            if block_x > 0 {
                let px = (block_x - 1) * 4 + 3;
                for y in 0..4 {
                    let py = block_y * 4 + y;
                    let mb_py = mb_y * 16 + py;
                    let mb_px = mb_x * 16 + px;
                    let idx = mb_py * self.width as usize + mb_px;
                    sum += self.y_buffer[idx] as i32;
                    count += 1;
                }
            } else if mb_x > 0 {
                let px = (mb_x - 1) * 16 + 15;
                for y in 0..4 {
                    let py = mb_y * 16 + block_y * 4 + y;
                    let idx = py * self.width as usize + px;
                    sum += self.y_buffer[idx] as i32;
                    count += 1;
                }
            }
        }

        if top_available {
            if block_y > 0 {
                let py = (block_y - 1) * 4 + 3;
                for x in 0..4 {
                    let px = block_x * 4 + x;
                    let mb_py = mb_y * 16 + py;
                    let mb_px = mb_x * 16 + px;
                    let idx = mb_py * self.width as usize + mb_px;
                    sum += self.y_buffer[idx] as i32;
                    count += 1;
                }
            } else if mb_y > 0 {
                let py = (mb_y - 1) * 16 + 15;
                for x in 0..4 {
                    let px = mb_x * 16 + block_x * 4 + x;
                    let idx = py * self.width as usize + px;
                    sum += self.y_buffer[idx] as i32;
                    count += 1;
                }
            }
        }

        if count > 0 {
            (sum + count / 2) / count
        } else {
            128
        }
    }

    fn get_chroma_dc_prediction(&self, mb_x: usize, mb_y: usize, block_x: usize, block_y: usize) -> i32 {
        let left_available = block_x > 0 || mb_x > 0;
        let top_available = block_y > 0 || mb_y > 0;

        let mut count = 0;

        if left_available {
            count += 4;
        }
        if top_available {
            count += 4;
        }

        if count > 0 {
            (128 * count + count / 2) / count
        } else {
            128
        }
    }

    fn hadamard_transform_dc(&self, block: &mut [[i32; 4]; 4]) {
        let mut temp = [[0i32; 4]; 4];

        for y in 0..4 {
            let s0 = block[y][0] + block[y][3];
            let s1 = block[y][1] + block[y][2];
            let s2 = block[y][1] - block[y][2];
            let s3 = block[y][0] - block[y][3];

            temp[y][0] = s0 + s1;
            temp[y][1] = s2 + s3;
            temp[y][2] = s0 - s1;
            temp[y][3] = s3 - s2;
        }

        for x in 0..4 {
            let s0 = temp[0][x] + temp[3][x];
            let s1 = temp[1][x] + temp[2][x];
            let s2 = temp[1][x] - temp[2][x];
            let s3 = temp[0][x] - temp[3][x];

            block[0][x] = s0 + s1;
            block[1][x] = s2 + s3;
            block[2][x] = s0 - s1;
            block[3][x] = s3 - s2;
        }
    }

    fn quantize_block(&self, block: &mut [[i32; 4]; 4], qp: i32, _is_intra: bool) {
        let qp_clip = qp.max(0).min(51);
        let q_bits = 15 + ((qp_clip / 6) as i32);
        
        let quant_mat = [
            [10, 13, 13, 15],
            [13, 14, 16, 18],
            [13, 16, 17, 20],
            [15, 18, 20, 23],
        ];

        let q_scale = if qp_clip % 6 == 0 { 1 } 
            else if qp_clip % 6 == 1 { 1 } 
            else if qp_clip % 6 == 2 { 2 }
            else if qp_clip % 6 == 3 { 2 }
            else if qp_clip % 6 == 4 { 3 }
            else { 4 };

        for y in 0..4 {
            for x in 0..4 {
                let mut level = block[y][x].abs();
                let m = quant_mat[y][x];
                let mf = m * q_scale;
                let shift = q_bits;
                
                level = (level * mf + (1 << (shift - 1))) >> shift;
                
                if block[y][x] < 0 {
                    block[y][x] = -level;
                } else {
                    block[y][x] = level;
                }
            }
        }
    }

    fn write_block_coeffs(&mut self, block: &[[i32; 4]; 4], _total_coeff: u32) {
        let zigzag = [
            (0, 0), (0, 1), (1, 0), (2, 0),
            (1, 1), (0, 2), (0, 3), (1, 2),
            (2, 1), (3, 0), (3, 1), (2, 2),
            (1, 3), (2, 3), (3, 2), (3, 3),
        ];

        let mut coeffs = Vec::new();
        for (y, x) in zigzag.iter() {
            coeffs.push(block[*y][*x]);
        }

        let mut last_non_zero = 0;
        for i in (0..16).rev() {
            if coeffs[i] != 0 {
                last_non_zero = i + 1;
                break;
            }
        }

        if last_non_zero == 0 {
            self.write_ue_golomb(1);
            self.write_ue_golomb(0);
            return;
        }

        let total_coeffs = last_non_zero as u32;
        let trailing_ones = 0;

        self.write_ue_golomb((total_coeffs << 4) | (trailing_ones & 0x0F));
        self.write_bits(0, 1);

        for i in 0..last_non_zero {
            let level = coeffs[i];
            if level != 0 {
                let abs_level = level.abs() as u32;
                let sign = if level < 0 { 1 } else { 0 };
                
                self.write_ue_golomb(abs_level - 1);
                self.write_bits(sign, 1);
            } else {
                self.write_bits(1, 1);
            }
        }
    }

    fn write_ue_golomb(&mut self, value: u32) {
        if value == 0 {
            self.write_bits(1, 1);
            return;
        }

        let mut tmp = value + 1;
        let mut len = 0;
        
        while tmp > 0 {
            tmp >>= 1;
            len += 1;
        }

        for _ in 0..(len - 1) {
            self.write_bits(0, 1);
        }

        self.write_bits(value + 1, len);
    }

    fn write_se_golomb(&mut self, value: i32) {
        let ue_value: u32 = if value <= 0 {
            (2 * (-value)) as u32
        } else {
            (2 * value - 1) as u32
        };
        self.write_ue_golomb(ue_value);
    }

    fn write_bits(&mut self, value: u32, num_bits: u32) {
        for i in (0..num_bits).rev() {
            let bit = (value >> i) & 1;
            
            let last_idx = self.bitstream.len() - 1;
            if self.bitstream.is_empty() || (self.bitstream[last_idx] & 1) == 0 {
                self.bitstream.push(0);
            }
            
            let last = self.bitstream.len() - 1;
            self.bitstream[last] = (self.bitstream[last] << 1) | bit as u8;
            
            if self.bitstream[last] == 0xFF {
                self.bitstream.push(0);
            }
        }
    }

    fn byte_align(&mut self) {
        while !self.bitstream.is_empty() && (self.bitstream.last().unwrap() & 1) == 0 {
            let last = self.bitstream.len() - 1;
            self.bitstream[last] <<= 1;
        }
    }

    fn read_macroblock(&self, mb_x: usize, mb_y: usize) -> Macroblock {
        let mut mb = Macroblock {
            y: [[0; 16]; 16],
            u: [[0; 8]; 8],
            v: [[0; 8]; 8],
        };

        let base_x = mb_x * 16;
        let base_y = mb_y * 16;

        for y in 0..16 {
            for x in 0..16 {
                let px = base_x + x;
                let py = base_y + y;
                let idx = py * self.width as usize + px;
                mb.y[y][x] = self.y_buffer[idx] as i32;
            }
        }

        let uv_base_x = mb_x * 8;
        let uv_base_y = mb_y * 8;
        let uv_width = (self.width / 2) as usize;

        for y in 0..8 {
            for x in 0..8 {
                let px = uv_base_x + x;
                let py = uv_base_y + y;
                let idx = py * uv_width + px;
                mb.u[y][x] = self.u_buffer[idx] as i32;
                mb.v[y][x] = self.v_buffer[idx] as i32;
            }
        }

        mb
    }

    fn rgba_to_yuv420(&mut self, rgba: &[u8]) {
        let width = self.width as usize;
        let height = self.height as usize;

        for j in 0..height {
            for i in 0..width {
                let idx = (j * width + i) * 4;
                let r = rgba[idx] as f32;
                let g = rgba[idx + 1] as f32;
                let b = rgba[idx + 2] as f32;

                let y = (0.299 * r + 0.587 * g + 0.114 * b) as u8;
                self.y_buffer[j * width + i] = y;

                if i % 2 == 0 && j % 2 == 0 {
                    let uv_idx = (j / 2) * (width / 2) + (i / 2);
                    
                    let u = (-0.14713 * r - 0.28886 * g + 0.436 * b + 128.0) as u8;
                    let v = (0.615 * r - 0.51499 * g - 0.10001 * b + 128.0) as u8;
                    
                    self.u_buffer[uv_idx] = u;
                    self.v_buffer[uv_idx] = v;
                }
            }
        }
    }

    pub fn get_width(&self) -> u32 {
        self.width
    }

    pub fn get_height(&self) -> u32 {
        self.height
    }
}

#[wasm_bindgen]
pub struct RtpPacketParser {
    video_buffer: std::collections::HashMap<u16, Vec<u8>>,
    fec_buffer: std::collections::HashMap<u16, Vec<u8>>,
    last_video_seq: u16,
    last_audio_seq: u16,
    video_jitter_buffer: std::collections::BTreeMap<u32, Vec<u8>>,
    audio_jitter_buffer: std::collections::BTreeMap<u32, Vec<u8>>,
    base_ntp_time: u64,
    base_rtp_video: u32,
    base_rtp_audio: u32,
    sync_offset_ms: f64,
    lost_packets: std::collections::VecDeque<u16>,
    last_frame: Vec<u8>,
    concealment_count: u32,
}

#[wasm_bindgen]
impl RtpPacketParser {
    #[wasm_bindgen(constructor)]
    pub fn new() -> RtpPacketParser {
        RtpPacketParser {
            video_buffer: std::collections::HashMap::new(),
            fec_buffer: std::collections::HashMap::new(),
            last_video_seq: 0,
            last_audio_seq: 0,
            video_jitter_buffer: std::collections::BTreeMap::new(),
            audio_jitter_buffer: std::collections::BTreeMap::new(),
            base_ntp_time: 0,
            base_rtp_video: 0,
            base_rtp_audio: 0,
            sync_offset_ms: 0.0,
            lost_packets: std::collections::VecDeque::new(),
            last_frame: Vec::new(),
            concealment_count: 0,
        }
    }

    pub fn parse(&mut self, data: &[u8]) -> Result<JsValue, JsValue> {
        if data.len() < 14 {
            return Err(JsValue::from_str("Packet too small"));
        }

        let magic = data[0];
        if magic != 0x01 {
            return Err(JsValue::from_str("Invalid magic byte"));
        }

        let payload_type = data[1];
        let sequence_number = u16::from_be_bytes([data[2], data[3]]);
        let timestamp = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let ssrc = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
        let marker = data[12] == 1;
        let is_keyframe = data[13] == 1;
        let payload_len = u32::from_be_bytes([data[14], data[15], data[16], data[17]]) as usize;
        
        if data.len() < 18 + payload_len {
            return Err(JsValue::from_str("Truncated packet"));
        }
        
        let payload = data[18..18 + payload_len].to_vec();

        let result = match payload_type {
            96 => self.handle_video_packet(sequence_number, timestamp, ssrc, marker, is_keyframe, payload),
            97 => self.handle_audio_packet(sequence_number, timestamp, ssrc, marker, payload),
            98 => self.handle_fec_packet(sequence_number, timestamp, ssrc, payload),
            _ => Err(JsValue::from_str(&format!("Unknown payload type: {}", payload_type))),
        }?;

        Ok(result)
    }

    fn handle_video_packet(&mut self, seq: u16, timestamp: u32, _ssrc: u32, marker: bool, is_keyframe: bool, payload: Vec<u8>) -> Result<JsValue, JsValue> {
        let expected_seq = self.last_video_seq.wrapping_add(1);
        
        if seq != expected_seq && self.last_video_seq != 0 {
            let mut lost = expected_seq;
            while lost != seq {
                if !self.lost_packets.contains(&lost) {
                    self.lost_packets.push_back(lost);
                }
                lost = lost.wrapping_add(1);
            }
            
            if self.lost_packets.len() > 50 {
                self.lost_packets.drain(0..self.lost_packets.len() - 50);
            }
        }
        
        self.last_video_seq = seq;
        
        if is_keyframe && self.base_ntp_time == 0 {
            self.base_ntp_time = H264Encoder::get_timestamp_ms();
            self.base_rtp_video = timestamp;
        }
        
        self.video_buffer.insert(seq, payload.clone());
        
        let is_retransmit = payload.len() > 3 && payload[0] == seq as u8 && payload[1] == (seq >> 8) as u8 && payload[2] == 0xFF;
        
        if marker && !is_retransmit {
            if let Some(frame_data) = self.assemble_frame(seq, timestamp) {
                self.video_jitter_buffer.insert(timestamp, frame_data.clone());
                self.last_frame = frame_data;
                self.concealment_count = 0;
                
                let ntp_time = self.rtp_to_ntp(timestamp, true);
                let data_b64 = base64_encode(&self.last_frame);
                let json_str = format!(
                    r#"{{"type":"video_frame","timestamp":{},"ntp_time":{},"is_keyframe":{},"data":"{}","lost_count":{}}}"#,
                    timestamp,
                    float_to_json(ntp_time),
                    is_keyframe,
                    json_escape(&data_b64),
                    self.lost_packets.len()
                );
                return Ok(JsValue::from_str(&json_str));
            }
        }
        
        let json_str = format!(
            r#"{{"type":"packet","payload_type":"video","sequence":{},"timestamp":{},"is_keyframe":{}}}"#,
            seq, timestamp, is_keyframe
        );
        Ok(JsValue::from_str(&json_str))
    }

    fn handle_audio_packet(&mut self, seq: u16, timestamp: u32, _ssrc: u32, marker: bool, payload: Vec<u8>) -> Result<JsValue, JsValue> {
        let expected_seq = self.last_audio_seq.wrapping_add(1);
        
        if seq != expected_seq && self.last_audio_seq != 0 {
            let mut lost = expected_seq;
            while lost != seq {
                if !self.lost_packets.contains(&lost) {
                    self.lost_packets.push_back(lost);
                }
                lost = lost.wrapping_add(1);
            }
        }
        
        self.last_audio_seq = seq;
        
        if self.base_ntp_time == 0 {
            self.base_ntp_time = H264Encoder::get_timestamp_ms();
            self.base_rtp_audio = timestamp;
        }
        
        if marker {
            self.audio_jitter_buffer.insert(timestamp, payload.clone());
            
            let ntp_time = self.rtp_to_ntp(timestamp, false);
            
            if payload.len() > 6 {
                let sample_count = u16::from_be_bytes([payload[2], payload[3]]);
                let mut pcm_data = Vec::with_capacity(sample_count as usize);
                
                let audio_data_start = 4;
                let audio_data_end = audio_data_start + (sample_count as usize * 2);
                
                if audio_data_end <= payload.len() {
                    for i in 0..sample_count as usize {
                        let idx = audio_data_start + i * 2;
                        let sample = i16::from_be_bytes([payload[idx], payload[idx + 1]]);
                        pcm_data.push(sample as f32 / 32768.0);
                    }
                    
                    let mut pcm_json = String::from("[");
                    for (i, &sample) in pcm_data.iter().enumerate() {
                        if i > 0 {
                            pcm_json.push(',');
                        }
                        pcm_json.push_str(&float_to_json(sample as f64));
                    }
                    pcm_json.push(']');
                    
                    let json_str = format!(
                        r#"{{"type":"audio_frame","timestamp":{},"ntp_time":{},"pcm_data":{},"sample_rate":48000}}"#,
                        timestamp,
                        float_to_json(ntp_time),
                        pcm_json
                    );
                    return Ok(JsValue::from_str(&json_str));
                }
            }
        }
        
        let json_str = format!(
            r#"{{"type":"packet","payload_type":"audio","sequence":{},"timestamp":{}}}"#,
            seq, timestamp
        );
        Ok(JsValue::from_str(&json_str))
    }

    fn handle_fec_packet(&mut self, seq: u16, _timestamp: u32, _ssrc: u32, payload: Vec<u8>) -> Result<JsValue, JsValue> {
        if payload.len() < 3 {
            return Err(JsValue::from_str("FEC packet too small"));
        }
        
        let base_seq = u16::from_be_bytes([payload[0], payload[1]]);
        let fec_count = payload[2] as usize;
        let xor_data = &payload[3..];
        
        let mut recovered_packets = Vec::new();
        
        let mut missing_packets = Vec::new();
        let mut present_packets = Vec::new();
        
        for i in 0..fec_count {
            let check_seq = base_seq.wrapping_add(i as u16);
            if let Some(pkt) = self.video_buffer.get(&check_seq) {
                present_packets.push((check_seq, pkt.clone()));
            } else {
                missing_packets.push(check_seq);
            }
        }
        
        if missing_packets.len() == 1 && present_packets.len() >= fec_count - 1 {
            let missing_seq = missing_packets[0];
            let mut recovered = xor_data.to_vec();
            
            for (_, pkt) in &present_packets {
                for (i, &byte) in pkt.iter().enumerate() {
                    if i < recovered.len() {
                        recovered[i] ^= byte;
                    }
                }
            }
            
            self.video_buffer.insert(missing_seq, recovered.clone());
            recovered_packets.push(missing_seq);
            
            self.lost_packets.retain(|&s| s != missing_seq);
        }
        
        self.fec_buffer.insert(seq, payload);
        
        let mut recovered_json = String::from("[");
        for (i, &seq) in recovered_packets.iter().enumerate() {
            if i > 0 {
                recovered_json.push(',');
            }
            recovered_json.push_str(&format!("{}", seq));
        }
        recovered_json.push(']');
        
        let json_str = format!(
            r#"{{"type":"fec_packet","base_seq":{},"fec_count":{},"recovered_packets":{},"still_missing":{}}}"#,
            base_seq,
            fec_count,
            recovered_json,
            missing_packets.len() - recovered_packets.len()
        );
        Ok(JsValue::from_str(&json_str))
    }

    fn assemble_frame(&mut self, last_seq: u16, _timestamp: u32) -> Option<Vec<u8>> {
        let mut frame = Vec::new();
        let mut current_seq = last_seq;
        let mut collected = Vec::new();
        
        loop {
            if let Some(pkt) = self.video_buffer.get(&current_seq) {
                collected.push((current_seq, pkt.clone()));
                
                if current_seq == 0 {
                    break;
                }
                current_seq = current_seq.wrapping_sub(1);
                
                if collected.len() > 100 {
                    break;
                }
            } else {
                break;
            }
        }
        
        collected.sort_by_key(|(seq, _)| *seq);
        
        for (seq, pkt) in &collected {
            if pkt.len() < 1 {
                continue;
            }
            
            let nal_header = pkt[0];
            let nal_type = nal_header & 0x1F;
            
            if nal_type == 28 {
                if pkt.len() < 2 {
                    continue;
                }
                let fu_header = pkt[1];
                let is_start = (fu_header & 0x80) != 0;
                let _is_end = (fu_header & 0x40) != 0;
                let fu_type = fu_header & 0x1F;
                
                if is_start {
                    frame.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
                    frame.push((nal_header & 0xE0) | fu_type);
                    frame.extend_from_slice(&pkt[2..]);
                } else {
                    frame.extend_from_slice(&pkt[2..]);
                }
            } else {
                frame.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
                frame.extend_from_slice(pkt);
            }
            
            self.video_buffer.remove(seq);
        }
        
        if frame.is_empty() {
            None
        } else {
            Some(frame)
        }
    }

    pub fn get_concealment_frame(&mut self) -> Result<JsValue, JsValue> {
        if self.last_frame.is_empty() {
            return Err(JsValue::from_str("No previous frame for concealment"));
        }
        
        self.concealment_count += 1;
        
        let mut concealed = self.last_frame.clone();
        
        if concealed.len() > 100 {
            for i in 0..(concealed.len() / 4) {
                let idx = i * 4 + 1;
                if idx < concealed.len() {
                    concealed[idx] = concealed[idx].saturating_add(self.concealment_count as u8 * 2);
                }
            }
        }
        
        let data_b64 = base64_encode(&concealed);
        let json_str = format!(
            r#"{{"type":"concealment_frame","data":"{}","concealment_count":{}}}"#,
            json_escape(&data_b64),
            self.concealment_count
        );
        Ok(JsValue::from_str(&json_str))
    }

    pub fn get_lost_packets(&mut self, max_count: usize) -> Result<Vec<u16>, JsValue> {
        let count = max_count.min(self.lost_packets.len());
        let lost: Vec<u16> = self.lost_packets.drain(0..count).collect();
        Ok(lost)
    }

    pub fn get_video_frame(&mut self, current_playout_time_ms: f64) -> Result<JsValue, JsValue> {
        if self.video_jitter_buffer.is_empty() {
            return Err(JsValue::from_str("No video frames available"));
        }
        
        let target_rtp = self.ntp_to_rtp(current_playout_time_ms, true);
        
        let mut best_key = None;
        let mut min_diff = u32::MAX;
        
        for &key in self.video_jitter_buffer.keys() {
            let diff = if key > target_rtp {
                key - target_rtp
            } else {
                target_rtp - key
            };
            
            if diff < min_diff {
                min_diff = diff;
                best_key = Some(key);
            }
        }
        
        if let Some(key) = best_key {
            if min_diff < 90000 {
                if let Some(frame) = self.video_jitter_buffer.remove(&key) {
                    let ntp_time = self.rtp_to_ntp(key, true);
                    
                    let data_b64 = base64_encode(&frame);
                    let json_str = format!(
                        r#"{{"type":"video_frame","timestamp":{},"ntp_time":{},"data":"{}","buffer_size":{}}}"#,
                        key,
                        float_to_json(ntp_time),
                        json_escape(&data_b64),
                        self.video_jitter_buffer.len()
                    );
                    return Ok(JsValue::from_str(&json_str));
                }
            }
        }
        
        Err(JsValue::from_str("No suitable frame for playout time"))
    }

    pub fn get_audio_frame(&mut self, current_playout_time_ms: f64) -> Result<JsValue, JsValue> {
        if self.audio_jitter_buffer.is_empty() {
            return Err(JsValue::from_str("No audio frames available"));
        }
        
        let target_rtp = self.ntp_to_rtp(current_playout_time_ms, false);
        
        let mut best_key = None;
        let mut min_diff = u32::MAX;
        
        for &key in self.audio_jitter_buffer.keys() {
            let diff = if key > target_rtp {
                key - target_rtp
            } else {
                target_rtp - key
            };
            
            if diff < min_diff {
                min_diff = diff;
                best_key = Some(key);
            }
        }
        
        if let Some(key) = best_key {
            if min_diff < 48000 {
                if let Some(payload) = self.audio_jitter_buffer.remove(&key) {
                    let ntp_time = self.rtp_to_ntp(key, false);
                    
                    let mut pcm_data = Vec::new();
                    if payload.len() > 6 {
                        let sample_count = u16::from_be_bytes([payload[2], payload[3]]);
                        let audio_data_start = 4;
                        let audio_data_end = audio_data_start + (sample_count as usize * 2);
                        
                        if audio_data_end <= payload.len() {
                            for i in 0..sample_count as usize {
                                let idx = audio_data_start + i * 2;
                                let sample = i16::from_be_bytes([payload[idx], payload[idx + 1]]);
                                pcm_data.push(sample as f32 / 32768.0);
                            }
                        }
                    }
                    
                    let mut pcm_json = String::from("[");
                    for (i, &sample) in pcm_data.iter().enumerate() {
                        if i > 0 {
                            pcm_json.push(',');
                        }
                        pcm_json.push_str(&float_to_json(sample as f64));
                    }
                    pcm_json.push(']');
                    
                    let json_str = format!(
                        r#"{{"type":"audio_frame","timestamp":{},"ntp_time":{},"pcm_data":{},"sample_rate":48000,"buffer_size":{}}}"#,
                        key,
                        float_to_json(ntp_time),
                        pcm_json,
                        self.audio_jitter_buffer.len()
                    );
                    return Ok(JsValue::from_str(&json_str));
                }
            }
        }
        
        Err(JsValue::from_str("No suitable audio frame for playout time"))
    }

    pub fn set_sync_offset(&mut self, offset_ms: f64) {
        self.sync_offset_ms = offset_ms;
    }

    pub fn get_sync_offset(&self) -> f64 {
        self.sync_offset_ms
    }

    pub fn compute_av_sync(&self) -> f64 {
        let mut video_ts = 0u32;
        let mut audio_ts = 0u32;
        
        if let Some((&k, _)) = self.video_jitter_buffer.iter().next() {
            video_ts = k;
        }
        
        if let Some((&k, _)) = self.audio_jitter_buffer.iter().next() {
            audio_ts = k;
        }
        
        if video_ts == 0 || audio_ts == 0 {
            return 0.0;
        }
        
        let video_ms = (video_ts as f64) / 90.0;
        let audio_ms = (audio_ts as f64) / 48.0;
        
        video_ms - audio_ms
    }

    pub fn get_jitter_buffer_size(&self) -> usize {
        self.video_jitter_buffer.len() + self.audio_jitter_buffer.len()
    }

    pub fn clear_buffers(&mut self) {
        self.video_jitter_buffer.clear();
        self.audio_jitter_buffer.clear();
        self.video_buffer.clear();
        self.fec_buffer.clear();
        self.lost_packets.clear();
    }

    fn rtp_to_ntp(&self, rtp_ts: u32, is_video: bool) -> f64 {
        let base_rtp = if is_video { self.base_rtp_video } else { self.base_rtp_audio };
        let clock_rate = if is_video { 90000.0 } else { 48000.0 };
        
        let diff = (rtp_ts as i64 - base_rtp as i64) as f64;
        
        (self.base_ntp_time as f64) + (diff / clock_rate * 1000.0) + self.sync_offset_ms
    }

    fn ntp_to_rtp(&self, ntp_ms: f64, is_video: bool) -> u32 {
        let base_rtp = if is_video { self.base_rtp_video } else { self.base_rtp_audio };
        let clock_rate = if is_video { 90000.0 } else { 48000.0 };
        
        let diff_ms = ntp_ms - (self.base_ntp_time as f64) - self.sync_offset_ms;
        let diff_rtp = (diff_ms / 1000.0 * clock_rate) as i64;
        
        if diff_rtp >= 0 {
            base_rtp.wrapping_add(diff_rtp as u32)
        } else {
            base_rtp.wrapping_sub((-diff_rtp) as u32)
        }
    }
}

#[wasm_bindgen]
pub fn create_image_data_from_rgba(width: u32, height: u32, data: &[u8]) -> Result<ImageData, JsValue> {
    ImageData::new_with_u8_clamped_array_and_sh(
        Clamped(data),
        width,
        height,
    )
}

#[wasm_bindgen]
pub fn parse_rtp_packet(data: &[u8]) -> Result<JsValue, JsValue> {
    let mut parser = RtpPacketParser::new();
    parser.parse(data)
}
