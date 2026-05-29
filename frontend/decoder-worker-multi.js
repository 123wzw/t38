const MAX_STREAMS = 4;
const JITTER_DELAY_MS = 150;
const MAX_CONCEALMENT_FRAMES = 10;
const NACK_INTERVAL_MS = 50;
const MAX_NACK_RETRIES = 3;

const VIDEO_CLOCK_RATE = 90000;
const AUDIO_CLOCK_RATE = 48000;

const streams = {};

for (let i = 1; i <= MAX_STREAMS; i++) {
    streams[i] = {
        videoBuffer: new Map(),
        audioBuffer: new Map(),
        fecBuffer: new Map(),
        lastVideoSeq: 0,
        lastAudioSeq: 0,
        videoJitterBuffer: new Map(),
        audioJitterBuffer: new Map(),
        baseNtpTime: 0,
        baseRtpVideo: 0,
        baseRtpAudio: 0,
        syncOffsetMs: 0,
        lostPackets: new Set(),
        nackRetries: new Map(),
        lastNackTime: 0,
        lastFrame: null,
        concealmentCount: 0,
        stats: {
            videoPackets: 0,
            audioPackets: 0,
            fecPackets: 0,
            lostPackets: 0,
            fecRecovered: 0,
            retransmitReceived: 0,
            concealmentFrames: 0
        }
    };
}

function log(message, type = 'info') {
    postMessage({ type: 'log', message: `[MultiDecoder] ${message}`, logType: type });
}

function parseRtpPacket(data) {
    if (data.length < 19) return null;
    
    const streamId = data[0];
    const magic = data[1];
    if (magic !== 0x01) return null;
    
    return {
        streamId: streamId,
        pt: data[2],
        seq: (data[3] << 8) | data[4],
        ts: (data[5] << 24) | (data[6] << 16) | (data[7] << 8) | data[8],
        ssrc: (data[9] << 24) | (data[10] << 16) | (data[11] << 8) | data[12],
        marker: data[13],
        keyframe: data[14],
        length: (data[15] << 24) | (data[16] << 16) | (data[17] << 8) | data[18],
        payload: data.slice(19)
    };
}

function rtpToNtp(stream, rtpTs, isVideo) {
    const baseRtp = isVideo ? stream.baseRtpVideo : stream.baseRtpAudio;
    const clockRate = isVideo ? VIDEO_CLOCK_RATE : AUDIO_CLOCK_RATE;
    const diff = (rtpTs - baseRtp) / clockRate * 1000;
    return stream.baseNtpTime + diff + stream.syncOffsetMs;
}

function checkPacketLoss(stream, currentSeq, lastSeq, isVideo) {
    const expectedSeq = lastSeq + 1;
    if (currentSeq !== expectedSeq && lastSeq !== 0) {
        for (let seq = expectedSeq; seq !== currentSeq; seq++) {
            if (!stream.lostPackets.has(seq)) {
                stream.lostPackets.add(seq);
                stream.nackRetries.set(seq, 0);
                stream.stats.lostPackets++;
            }
        }
    }
}

function sendNACK(streamId, stream) {
    const now = Date.now();
    if (now - stream.lastNackTime < NACK_INTERVAL_MS) return;
    if (stream.lostPackets.size === 0) return;
    
    stream.lastNackTime = now;
    
    const lostArray = Array.from(stream.lostPackets).slice(0, 20);
    const data = new Uint8Array(4 + lostArray.length * 2);
    data[0] = 0x02;
    data[1] = 0x01;
    data[2] = streamId;
    data[3] = lostArray.length;
    
    lostArray.forEach((seq, i) => {
        data[4 + i * 2] = (seq >> 8) & 0xFF;
        data[5 + i * 2] = seq & 0xFF;
        
        const retries = stream.nackRetries.get(seq) || 0;
        if (retries >= MAX_NACK_RETRIES) {
            stream.lostPackets.delete(seq);
            stream.nackRetries.delete(seq);
        } else {
            stream.nackRetries.set(seq, retries + 1);
        }
    });
    
    postMessage({ type: 'nack', data: data.buffer });
}

function processFec(streamId, stream, packet) {
    if (packet.payload.length < 3) return;
    
    const baseSeq = (packet.payload[0] << 8) | packet.payload[1];
    const fecCount = packet.payload[2];
    const xorData = packet.payload.slice(3);
    
    stream.fecBuffer.set(packet.seq, { baseSeq, fecCount, xorData });
    
    let missingCount = 0;
    let missingSeq = -1;
    let xorResult = new Uint8Array(xorData.length);
    
    for (let i = 0; i < fecCount; i++) {
        const seq = baseSeq + i;
        const pkt = stream.videoBuffer.get(seq);
        if (!pkt) {
            missingCount++;
            missingSeq = seq;
        } else {
            for (let j = 0; j < Math.min(xorData.length, pkt.length); j++) {
                xorResult[j] ^= pkt[j];
            }
        }
    }
    
    if (missingCount === 1) {
        const recovered = xorResult;
        stream.videoBuffer.set(missingSeq, recovered);
        stream.lostPackets.delete(missingSeq);
        stream.nackRetries.delete(missingSeq);
        stream.stats.fecRecovered++;
        postMessage({ type: 'fecRecovered', streamId, seq: missingSeq });
    }
}

function handleVideoPacket(streamId, stream, packet) {
    checkPacketLoss(stream, packet.seq, stream.lastVideoSeq, true);
    stream.lastVideoSeq = packet.seq;
    stream.stats.videoPackets++;
    
    stream.videoBuffer.set(packet.seq, packet.payload);
    stream.lostPackets.delete(packet.seq);
    stream.nackRetries.delete(packet.seq);
    
    if (stream.baseNtpTime === 0) {
        stream.baseNtpTime = Date.now();
        stream.baseRtpVideo = packet.ts;
    }
    
    if (packet.marker) {
        const frameData = assembleFrame(stream, packet.seq);
        if (frameData) {
            stream.videoJitterBuffer.set(packet.ts, frameData);
            stream.lastFrame = frameData;
            stream.concealmentCount = 0;
        }
    }
    
    sendNACK(streamId, stream);
}

function handleAudioPacket(streamId, stream, packet) {
    checkPacketLoss(stream, packet.seq, stream.lastAudioSeq, false);
    stream.lastAudioSeq = packet.seq;
    stream.stats.audioPackets++;
    
    stream.audioBuffer.set(packet.seq, packet.payload);
    
    if (stream.baseNtpTime === 0) {
        stream.baseNtpTime = Date.now();
        stream.baseRtpAudio = packet.ts;
    }
    
    if (packet.marker) {
        stream.audioJitterBuffer.set(packet.ts, packet.payload);
    }
}

function assembleFrame(stream, lastSeq) {
    const frame = [];
    let currentSeq = lastSeq;
    const collected = [];
    
    while (true) {
        const pkt = stream.videoBuffer.get(currentSeq);
        if (pkt) {
            collected.push({ seq: currentSeq, data: pkt });
            if (collected.length > 100) break;
            currentSeq--;
        } else {
            break;
        }
    }
    
    collected.sort((a, b) => a.seq - b.seq);
    
    for (const { data } of collected) {
        if (data.length < 1) continue;
        
        const nalHeader = data[0];
        const nalType = nalHeader & 0x1F;
        
        if (nalType === 28) {
            if (data.length < 2) continue;
            const fuHeader = data[1];
            const isStart = (fuHeader & 0x80) !== 0;
            const fuType = fuHeader & 0x1F;
            
            if (isStart) {
                frame.push(0x00, 0x00, 0x00, 0x01);
                frame.push((nalHeader & 0xE0) | fuType);
                frame.push(...data.slice(2));
            } else {
                frame.push(...data.slice(2));
            }
        } else {
            frame.push(0x00, 0x00, 0x00, 0x01);
            frame.push(...data);
        }
    }
    
    return new Uint8Array(frame);
}

function getVideoFrame(streamId, stream, playoutTime) {
    if (stream.videoJitterBuffer.size === 0) {
        if (stream.lastFrame && stream.concealmentCount < MAX_CONCEALMENT_FRAMES) {
            stream.concealmentCount++;
            stream.stats.concealmentFrames++;
            return {
                type: 'concealment',
                streamId,
                data: stream.lastFrame,
                concealmentCount: stream.concealmentCount
            };
        }
        return null;
    }
    
    const targetDiff = (playoutTime - stream.baseNtpTime - stream.syncOffsetMs) / 1000 * VIDEO_CLOCK_RATE;
    const targetRtp = stream.baseRtpVideo + targetDiff;
    
    let bestKey = null;
    let minDiff = Infinity;
    
    for (const key of stream.videoJitterBuffer.keys()) {
        const diff = Math.abs(key - targetRtp);
        if (diff < minDiff) {
            minDiff = diff;
            bestKey = key;
        }
    }
    
    if (bestKey !== null && minDiff < VIDEO_CLOCK_RATE) {
        const frame = stream.videoJitterBuffer.get(bestKey);
        stream.videoJitterBuffer.delete(bestKey);
        
        const cleanMap = new Map();
        for (const [key, value] of stream.videoJitterBuffer) {
            if (Math.abs(key - targetRtp) < VIDEO_CLOCK_RATE) {
                cleanMap.set(key, value);
            }
        }
        stream.videoJitterBuffer = cleanMap;
        
        return {
            type: 'videoFrame',
            streamId,
            timestamp: bestKey,
            ntpTime: rtpToNtp(stream, bestKey, true),
            data: frame,
            bufferSize: stream.videoJitterBuffer.size
        };
    }
    
    return null;
}

function getAudioFrame(streamId, stream, playoutTime) {
    if (stream.audioJitterBuffer.size === 0) return null;
    
    const targetDiff = (playoutTime - stream.baseNtpTime - stream.syncOffsetMs) / 1000 * AUDIO_CLOCK_RATE;
    const targetRtp = stream.baseRtpAudio + targetDiff;
    
    let bestKey = null;
    let minDiff = Infinity;
    
    for (const key of stream.audioJitterBuffer.keys()) {
        const diff = Math.abs(key - targetRtp);
        if (diff < minDiff) {
            minDiff = diff;
            bestKey = key;
        }
    }
    
    if (bestKey !== null && minDiff < AUDIO_CLOCK_RATE) {
        const payload = stream.audioJitterBuffer.get(bestKey);
        stream.audioJitterBuffer.delete(bestKey);
        
        const pcmData = [];
        if (payload.length > 6) {
            const sampleCount = (payload[2] << 8) | payload[3];
            const audioDataStart = 4;
            const audioDataEnd = audioDataStart + sampleCount * 2;
            
            if (audioDataEnd <= payload.length) {
                for (let i = 0; i < sampleCount; i++) {
                    const idx = audioDataStart + i * 2;
                    const sample = (payload[idx] << 8) | payload[idx + 1];
                    const signedSample = sample > 32767 ? sample - 65536 : sample;
                    pcmData.push(signedSample / 32768.0);
                }
            }
        }
        
        return {
            type: 'audioFrame',
            streamId,
            timestamp: bestKey,
            ntpTime: rtpToNtp(stream, bestKey, false),
            pcmData: pcmData,
            sampleRate: AUDIO_CLOCK_RATE,
            bufferSize: stream.audioJitterBuffer.size
        };
    }
    
    return null;
}

onmessage = function(e) {
    const msg = e.data;
    
    switch (msg.type) {
        case 'parse':
            const packet = parseRtpPacket(new Uint8Array(msg.data));
            if (packet && streams[packet.streamId]) {
                const stream = streams[packet.streamId];
                if (packet.pt === 96) {
                    handleVideoPacket(packet.streamId, stream, packet);
                } else if (packet.pt === 97) {
                    handleAudioPacket(packet.streamId, stream, packet);
                } else if (packet.pt === 98) {
                    stream.stats.fecPackets++;
                    processFec(packet.streamId, stream, packet);
                }
            }
            break;
            
        case 'getVideoFrame':
            if (streams[msg.streamId]) {
                const frame = getVideoFrame(msg.streamId, streams[msg.streamId], msg.playoutTime);
                if (frame) {
                    postMessage(frame);
                }
            }
            break;
            
        case 'getAudioFrame':
            if (streams[msg.streamId]) {
                const frame = getAudioFrame(msg.streamId, streams[msg.streamId], msg.playoutTime);
                if (frame) {
                    postMessage(frame);
                }
            }
            break;
            
        case 'setSyncOffset':
            if (streams[msg.streamId]) {
                streams[msg.streamId].syncOffsetMs = msg.offsetMs;
            }
            break;
            
        case 'clear':
            for (const streamId in streams) {
                const stream = streams[streamId];
                stream.videoBuffer.clear();
                stream.audioBuffer.clear();
                stream.fecBuffer.clear();
                stream.videoJitterBuffer.clear();
                stream.audioJitterBuffer.clear();
                stream.lostPackets.clear();
                stream.nackRetries.clear();
                stream.lastFrame = null;
                stream.concealmentCount = 0;
            }
            break;
            
        case 'requestKeyframe':
            const keyframeReq = new Uint8Array(3);
            keyframeReq[0] = 0x02;
            keyframeReq[1] = 0x02;
            keyframeReq[2] = msg.streamId;
            postMessage({ type: 'requestKeyframe', data: keyframeReq.buffer });
            break;
            
        case 'subscribe':
            const subData = new Uint8Array(4);
            subData[0] = 0x03;
            subData[1] = 0x01;
            subData[2] = msg.streamId;
            subData[3] = msg.action;
            postMessage({ type: 'subscribe', data: subData.buffer });
            break;
            
        case 'getStats':
            const allStats = {};
            for (const streamId in streams) {
                allStats[streamId] = { ...streams[streamId].stats };
            }
            postMessage({ type: 'stats', stats: allStats });
            break;
    }
};

log('多路流解码器 Worker 已初始化');
postMessage({ type: 'ready' });
