let videoWidth = 0;
let videoHeight = 0;
let isInitialized = false;

let lastVideoSeq = 0;
let lastAudioSeq = 0;
let baseNtpTime = 0;
let baseRtpVideo = 0;
let baseRtpAudio = 0;
let syncOffsetMs = 0;

let videoJitterBuffer = new Map();
let audioJitterBuffer = new Map();
let packetBuffer = new Map();
let fecBuffer = new Map();

let lastFrameData = null;
let concealmentCount = 0;
let lostPackets = [];
let recoveredPackets = [];

let stats = {
    videoPackets: 0,
    audioPackets: 0,
    fecPackets: 0,
    lostPackets: 0,
    recoveredPackets: 0,
    concealmentFrames: 0,
    nackSent: 0,
    retransmitReceived: 0
};

let frameBuffer = [];
let audioBuffer = [];

let firstFrameReceived = false;
let playoutStartTime = 0;

const VIDEO_CLOCK_RATE = 90000;
const AUDIO_CLOCK_RATE = 48000;
const JITTER_DELAY_MS = 150;
const MAX_CONCEALMENT_FRAMES = 10;
const NACK_INTERVAL_MS = 50;
const MAX_NACK_RETRIES = 3;

let nackTimers = new Map();

function log(message, type = 'info') {
    self.postMessage({
        type: 'log',
        message: message,
        logType: type
    });
}

function init(width, height) {
    videoWidth = width;
    videoHeight = height;
    isInitialized = true;
    log(`解码器已初始化 (${width}x${height})`, 'success');
    self.postMessage({ type: 'ready' });
}

function parseRtpPacket(data) {
    if (data.length < 18) {
        return null;
    }

    if (data[0] !== 0x01) {
        return null;
    }

    const payloadType = data[1];
    const sequenceNumber = (data[2] << 8) | data[3];
    const timestamp = (data[4] << 24) | (data[5] << 16) | (data[6] << 8) | data[7];
    const ssrc = (data[8] << 24) | (data[9] << 16) | (data[10] << 8) | data[11];
    const marker = data[12] === 1;
    const isKeyframe = data[13] === 1;
    const payloadLength = (data[14] << 24) | (data[15] << 16) | (data[16] << 8) | data[17];

    if (data.length < 18 + payloadLength) {
        return null;
    }

    const payload = data.slice(18, 18 + payloadLength);

    return {
        payloadType,
        sequenceNumber,
        timestamp,
        ssrc,
        marker,
        isKeyframe,
        payloadLength,
        payload
    };
}

function rtpToNtp(rtpTs, isVideo) {
    const baseRtp = isVideo ? baseRtpVideo : baseRtpAudio;
    const clockRate = isVideo ? VIDEO_CLOCK_RATE : AUDIO_CLOCK_RATE;

    let diff;
    if (rtpTs >= baseRtp) {
        diff = (rtpTs - baseRtp) / clockRate * 1000;
    } else {
        diff = -(baseRtp - rtpTs) / clockRate * 1000;
    }

    return baseNtpTime + diff + syncOffsetMs;
}

function ntpToRtp(ntpMs, isVideo) {
    const baseRtp = isVideo ? baseRtpVideo : baseRtpAudio;
    const clockRate = isVideo ? VIDEO_CLOCK_RATE : AUDIO_CLOCK_RATE;

    const diffMs = ntpMs - baseNtpTime - syncOffsetMs;
    const diffRtp = Math.round(diffMs / 1000 * clockRate);

    if (diffRtp >= 0) {
        return baseRtp + diffRtp;
    } else {
        return baseRtp - Math.abs(diffRtp);
    }
}

function checkPacketLoss(currentSeq, lastSeq, isVideo) {
    if (lastSeq === 0) return [];

    const lost = [];
    let expected = (lastSeq + 1) & 0xFFFF;

    while (expected !== currentSeq) {
        lost.push(expected);
        expected = (expected + 1) & 0xFFFF;
        
        if (lost.length > 50) break;
    }

    return lost;
}

function sendNack(lostSeqs) {
    if (lostSeqs.length === 0) return;

    const request = new Uint8Array(3 + lostSeqs.length * 2);
    request[0] = 0x02;
    request[1] = 0x01;
    request[2] = lostSeqs.length;

    for (let i = 0; i < lostSeqs.length; i++) {
        const idx = 3 + i * 2;
        request[idx] = (lostSeqs[i] >> 8) & 0xFF;
        request[idx + 1] = lostSeqs[i] & 0xFF;
        
        if (!nackTimers.has(lostSeqs[i])) {
            nackTimers.set(lostSeqs[i], { count: 0, lastSent: Date.now() });
        }
    }

    stats.nackSent += lostSeqs.length;
    self.postMessage({ type: 'nack', data: request.buffer, lostSeqs: lostSeqs });
    
    log(`发送 NACK 请求: ${lostSeqs.length} 个包丢失 (#${lostSeqs.join(', #')})`, 'warning');
}

function processNackRetries() {
    const now = Date.now();
    const toResend = [];

    for (const [seq, info] of nackTimers.entries()) {
        if (info.count < MAX_NACK_RETRIES && now - info.lastSent > NACK_INTERVAL_MS) {
            toResend.push(seq);
            info.count++;
            info.lastSent = now;
        }
        if (info.count >= MAX_NACK_RETRIES) {
            nackTimers.delete(seq);
            stats.lostPackets++;
            
            if (packetBuffer.size > 100) {
                triggerKeyframeRequest();
            }
        }
    }

    if (toResend.length > 0) {
        sendNack(toResend);
    }
}

function triggerKeyframeRequest() {
    log('丢包过多，请求关键帧', 'warning');
    self.postMessage({ type: 'requestKeyframe' });
    concealmentCount = 0;
}

function processFec(fecPacket) {
    if (fecPacket.payload.length < 3) return;

    const baseSeq = (fecPacket.payload[0] << 8) | fecPacket.payload[1];
    const fecCount = fecPacket.payload[2];
    const xorData = fecPacket.payload.slice(3);

    const missing = [];
    const present = [];

    for (let i = 0; i < fecCount; i++) {
        const checkSeq = (baseSeq + i) & 0xFFFF;
        if (packetBuffer.has(checkSeq)) {
            present.push({ seq: checkSeq, data: packetBuffer.get(checkSeq).payload });
        } else {
            missing.push(checkSeq);
        }
    }

    if (missing.length === 1 && present.length >= fecCount - 1) {
        const recovered = new Uint8Array(xorData.length);
        
        for (let i = 0; i < xorData.length; i++) {
            recovered[i] = xorData[i];
            for (const p of present) {
                if (i < p.data.length) {
                    recovered[i] ^= p.data[i];
                }
            }
        }

        const recoveredSeq = missing[0];
        const isRetransmit = recovered.length > 3 && 
                            recovered[0] === (recoveredSeq & 0xFF) && 
                            recovered[1] === ((recoveredSeq >> 8) & 0xFF) && 
                            recovered[2] === 0xFF;
        
        const actualPayload = isRetransmit ? recovered.slice(3) : recovered;

        const recoveredPkt = {
            payloadType: 96,
            sequenceNumber: recoveredSeq,
            timestamp: fecPacket.timestamp,
            ssrc: 0x12345678,
            marker: false,
            isKeyframe: false,
            payloadLength: actualPayload.length,
            payload: actualPayload,
            recovered: true
        };

        packetBuffer.set(recoveredSeq, recoveredPkt);
        recoveredPackets.push(recoveredSeq);
        stats.recoveredPackets++;
        nackTimers.delete(recoveredSeq);

        log(`FEC 恢复丢失包 #${recoveredSeq}`, 'success');
        self.postMessage({ type: 'fecRecovered', seq: recoveredSeq });
    }

    fecBuffer.set(fecPacket.sequenceNumber, fecPacket);
    stats.fecPackets++;
}

function decodeVideo(packet) {
    if (packet.isKeyframe && baseNtpTime === 0) {
        baseNtpTime = Date.now();
        baseRtpVideo = packet.timestamp;
        playoutStartTime = baseNtpTime + JITTER_DELAY_MS;
        log(`设置基准时间: RTP=${baseRtpVideo}, NTP=${baseNtpTime}`, 'info');
    }

    const expectedSeq = (lastVideoSeq + 1) & 0xFFFF;
    if (packet.sequenceNumber !== expectedSeq && lastVideoSeq !== 0) {
        const lost = checkPacketLoss(packet.sequenceNumber, lastVideoSeq, true);
        if (lost.length > 0) {
            lostPackets.push(...lost);
            sendNack(lost);
        }
    }

    if (packet.payload.length > 3 && 
        packet.payload[0] === (packet.sequenceNumber & 0xFF) && 
        packet.payload[1] === ((packet.sequenceNumber >> 8) & 0xFF) && 
        packet.payload[2] === 0xFF) {
        packet.payload = packet.payload.slice(3);
        stats.retransmitReceived++;
        nackTimers.delete(packet.sequenceNumber);
        log(`收到重传包 #${packet.sequenceNumber}`, 'info');
    }

    lastVideoSeq = packet.sequenceNumber;
    packetBuffer.set(packet.sequenceNumber, packet);
    stats.videoPackets++;

    if (packet.marker) {
        const frameData = assembleFrame(packet.sequenceNumber);
        if (frameData) {
            const ntpTime = rtpToNtp(packet.timestamp, true);
            
            videoJitterBuffer.set(packet.timestamp, {
                data: frameData,
                ntpTime: ntpTime,
                isKeyframe: packet.isKeyframe,
                receivedAt: Date.now()
            });

            lastFrameData = frameData;
            concealmentCount = 0;

            if (!firstFrameReceived) {
                firstFrameReceived = true;
                self.postMessage({ type: 'firstFrame' });
            }
        }
    }

    if (packetBuffer.size > 200) {
        cleanupOldPackets();
    }
}

function assembleFrame(lastSeq) {
    const collected = [];
    let currentSeq = lastSeq;

    while (packetBuffer.has(currentSeq)) {
        const pkt = packetBuffer.get(currentSeq);
        collected.push({ seq: currentSeq, pkt: pkt });

        if (currentSeq === 0) break;
        currentSeq = (currentSeq - 1) & 0xFFFF;

        if (collected.length > 100) break;
    }

    collected.sort((a, b) => a.seq - b.seq);

    let frame = new Uint8Array();

    for (const { seq, pkt } of collected) {
        if (pkt.payload.length < 1) continue;

        const nalHeader = pkt.payload[0];
        const nalType = nalHeader & 0x1F;

        if (nalType === 28) {
            if (pkt.payload.length < 2) continue;
            const fuHeader = pkt.payload[1];
            const isStart = (fuHeader & 0x80) !== 0;
            const isEnd = (fuHeader & 0x40) !== 0;
            const fuType = fuHeader & 0x1F;

            if (isStart) {
                const startCode = new Uint8Array([0x00, 0x00, 0x00, 0x01]);
                const newNalHeader = (nalHeader & 0xE0) | fuType;
                const newData = new Uint8Array(startCode.length + 1 + pkt.payload.length - 2);
                newData.set(startCode, 0);
                newData[startCode.length] = newNalHeader;
                newData.set(pkt.payload.slice(2), startCode.length + 1);
                frame = concatUint8Array(frame, newData);
            } else {
                frame = concatUint8Array(frame, pkt.payload.slice(2));
            }
        } else {
            const startCode = new Uint8Array([0x00, 0x00, 0x00, 0x01]);
            const newData = new Uint8Array(startCode.length + pkt.payload.length);
            newData.set(startCode, 0);
            newData.set(pkt.payload, startCode.length);
            frame = concatUint8Array(frame, newData);
        }

        packetBuffer.delete(seq);
    }

    return frame.length > 0 ? frame : null;
}

function concatUint8Array(a, b) {
    const result = new Uint8Array(a.length + b.length);
    result.set(a, 0);
    result.set(b, a.length);
    return result;
}

function decodeAudio(packet) {
    if (baseNtpTime === 0) {
        baseNtpTime = Date.now();
        baseRtpAudio = packet.timestamp;
        log(`设置音频基准时间: RTP=${baseRtpAudio}`, 'info');
    }

    const expectedSeq = (lastAudioSeq + 1) & 0xFFFF;
    if (packet.sequenceNumber !== expectedSeq && lastAudioSeq !== 0) {
        const lost = checkPacketLoss(packet.sequenceNumber, lastAudioSeq, false);
        if (lost.length > 0) {
            sendNack(lost);
        }
    }

    lastAudioSeq = packet.sequenceNumber;
    stats.audioPackets++;

    if (packet.payload.length > 6) {
        const sampleCount = (packet.payload[2] << 8) | packet.payload[3];
        const pcmData = new Float32Array(sampleCount);

        const audioStart = 4;
        const audioEnd = audioStart + sampleCount * 2;

        if (audioEnd <= packet.payload.length) {
            for (let i = 0; i < sampleCount; i++) {
                const idx = audioStart + i * 2;
                const sample = (packet.payload[idx] << 8) | packet.payload[idx + 1];
                pcmData[i] = (sample > 32767 ? sample - 65536 : sample) / 32768.0;
            }

            const ntpTime = rtpToNtp(packet.timestamp, false);

            audioJitterBuffer.set(packet.timestamp, {
                data: pcmData,
                ntpTime: ntpTime,
                receivedAt: Date.now()
            });
        }
    }
}

function getConcealmentFrame() {
    if (!lastFrameData) return null;

    concealmentCount++;
    stats.concealmentFrames++;

    if (concealmentCount > MAX_CONCEALMENT_FRAMES) {
        log(`错误掩盖已达 ${MAX_CONCEALMENT_FRAMES} 帧，请求关键帧`, 'warning');
        triggerKeyframeRequest();
        return null;
    }

    const concealed = new Uint8Array(lastFrameData);
    
    const offset = Math.min(concealmentCount * 2, 64);
    for (let i = 0; i < concealed.length; i++) {
        if (i % 4 === 1) {
            concealed[i] = Math.min(255, concealed[i] + offset);
        }
    }

    log(`错误掩盖帧 #${concealmentCount}`, 'warning');
    return concealed;
}

function getVideoFrame(playoutTime) {
    if (videoJitterBuffer.size === 0) {
        return { type: 'concealment', data: getConcealmentFrame() };
    }

    const targetRtp = ntpToRtp(playoutTime, true);

    let bestKey = null;
    let minDiff = Infinity;

    for (const key of videoJitterBuffer.keys()) {
        const diff = Math.abs(key - targetRtp);
        if (diff < minDiff) {
            minDiff = diff;
            bestKey = key;
        }
    }

    if (bestKey !== null && minDiff < VIDEO_CLOCK_RATE / 2) {
        const frame = videoJitterBuffer.get(bestKey);
        videoJitterBuffer.delete(bestKey);
        
        return {
            type: 'video',
            data: frame.data,
            ntpTime: frame.ntpTime,
            isKeyframe: frame.isKeyframe,
            bufferSize: videoJitterBuffer.size
        };
    }

    return { type: 'concealment', data: getConcealmentFrame() };
}

function getAudioFrame(playoutTime) {
    if (audioJitterBuffer.size === 0) {
        return null;
    }

    const targetRtp = ntpToRtp(playoutTime, false);

    let bestKey = null;
    let minDiff = Infinity;

    for (const key of audioJitterBuffer.keys()) {
        const diff = Math.abs(key - targetRtp);
        if (diff < minDiff) {
            minDiff = diff;
            bestKey = key;
        }
    }

    if (bestKey !== null && minDiff < AUDIO_CLOCK_RATE / 2) {
        const frame = audioJitterBuffer.get(bestKey);
        audioJitterBuffer.delete(bestKey);
        
        return {
            type: 'audio',
            data: frame.data,
            ntpTime: frame.ntpTime,
            sampleRate: AUDIO_CLOCK_RATE,
            bufferSize: audioJitterBuffer.size
        };
    }

    return null;
}

function computeAVSync() {
    let videoTs = 0;
    let audioTs = 0;

    if (videoJitterBuffer.size > 0) {
        videoTs = Math.min(...videoJitterBuffer.keys());
    }
    if (audioJitterBuffer.size > 0) {
        audioTs = Math.min(...audioJitterBuffer.keys());
    }

    if (videoTs === 0 || audioTs === 0) return 0;

    const videoMs = videoTs / VIDEO_CLOCK_RATE * 1000;
    const audioMs = audioTs / AUDIO_CLOCK_RATE * 1000;

    return videoMs - audioMs;
}

function setSyncOffset(offsetMs) {
    syncOffsetMs = offsetMs;
    log(`设置同步偏移: ${offsetMs.toFixed(1)} ms`, 'info');
}

function cleanupOldPackets() {
    const cutoff = Date.now() - 3000;
    for (const [seq, pkt] of packetBuffer.entries()) {
        if (pkt.receivedAt && pkt.receivedAt < cutoff) {
            packetBuffer.delete(seq);
        }
    }
    if (fecBuffer.size > 50) {
        const keys = Array.from(fecBuffer.keys()).sort().slice(0, -25);
        for (const key of keys) {
            fecBuffer.delete(key);
        }
    }
}

function clearAll() {
    videoJitterBuffer.clear();
    audioJitterBuffer.clear();
    packetBuffer.clear();
    fecBuffer.clear();
    lostPackets = [];
    recoveredPackets = [];
    nackTimers.clear();
    lastVideoSeq = 0;
    lastAudioSeq = 0;
    baseNtpTime = 0;
    baseRtpVideo = 0;
    baseRtpAudio = 0;
    firstFrameReceived = false;
    concealmentCount = 0;
    lastFrameData = null;
}

function getStats() {
    return {
        ...stats,
        videoBufferSize: videoJitterBuffer.size,
        audioBufferSize: audioJitterBuffer.size,
        packetBufferSize: packetBuffer.size,
        pendingNack: nackTimers.size,
        avSync: computeAVSync(),
        syncOffset: syncOffsetMs
    };
}

self.onmessage = function(e) {
    const msg = e.data;

    switch (msg.type) {
        case 'init':
            init(msg.width, msg.height);
            break;

        case 'parse':
            const packet = parseRtpPacket(new Uint8Array(msg.data));
            if (!packet) {
                return;
            }

            if (packet.payloadType === 96) {
                processNackRetries();
                decodeVideo(packet);
            } else if (packet.payloadType === 97) {
                decodeAudio(packet);
            } else if (packet.payloadType === 98) {
                processFec(packet);
            }
            break;

        case 'getVideoFrame':
            const videoFrame = getVideoFrame(msg.playoutTime);
            self.postMessage({
                type: 'videoFrame',
                ...videoFrame,
                stats: getStats()
            });
            break;

        case 'getAudioFrame':
            const audioFrame = getAudioFrame(msg.playoutTime);
            if (audioFrame) {
                self.postMessage({
                    type: 'audioFrame',
                    ...audioFrame,
                    stats: getStats()
                });
            }
            break;

        case 'setSyncOffset':
            setSyncOffset(msg.offsetMs);
            break;

        case 'getStats':
            self.postMessage({ type: 'stats', stats: getStats() });
            break;

        case 'clear':
            clearAll();
            break;

        case 'retransmit':
            if (msg.data) {
                const retransPkt = parseRtpPacket(new Uint8Array(msg.data));
                if (retransPkt) {
                    decodeVideo(retransPkt);
                }
            }
            break;
    }
};
