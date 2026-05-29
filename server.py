#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
WebSocket 流媒体服务器 - SFU 架构 (Python 版本)
支持最多 4 路推流，多路接收端订阅，VR 多屏展示
"""

import asyncio
import websockets
import json
import time
from collections import deque
from typing import Optional, Set, Dict, Deque

MAX_RETRANSMIT_BUFFER = 200
MAX_STREAMS = 4

class SFUServer:
    def __init__(self):
        self.streams: Dict[int, Dict] = {}
        for stream_id in range(1, MAX_STREAMS + 1):
            self.streams[stream_id] = {
                'sender': None,
                'receivers': set(),
                'retransmit_buffer': deque(maxlen=MAX_RETRANSMIT_BUFFER),
                'stats': {
                    'video_packets': 0,
                    'audio_packets': 0,
                    'fec_packets': 0,
                    'retransmit_requests': 0,
                    'retransmit_sent': 0
                }
            }
        self.start_time = time.time()

    def parse_rtp_header(self, data: bytes):
        if len(data) < 18:
            return None
        if data[0] != 0x01:
            return None
        return {
            'pt': data[1],
            'seq': (data[2] << 8) | data[3],
            'ts': (data[4] << 24) | (data[5] << 16) | (data[6] << 8) | data[7],
            'ssrc': (data[8] << 24) | (data[9] << 16) | (data[10] << 8) | data[11],
            'marker': data[12],
            'keyframe': data[13]
        }

    def is_nack_request(self, data: bytes):
        if len(data) < 5:
            return None
        if data[0] == 0x02 and data[1] == 0x01:
            stream_id = data[2]
            count = data[3]
            lost_seqs = []
            for i in range(count):
                idx = 4 + i * 2
                if idx + 1 < len(data):
                    lost_seqs.append((data[idx] << 8) | data[idx + 1])
            return stream_id, lost_seqs
        return None

    def is_keyframe_request(self, data: bytes):
        if len(data) >= 3 and data[0] == 0x02 and data[1] == 0x02:
            return data[2]
        return None

    def is_subscribe_request(self, data: bytes):
        if len(data) >= 4 and data[0] == 0x03 and data[1] == 0x01:
            return data[2], data[3]
        return None

    async def handle_sender(self, websocket, stream_id: int):
        if stream_id not in self.streams:
            print(f"[SFU] 无效流 ID: {stream_id}")
            return
        
        if self.streams[stream_id]['sender']:
            print(f"[SFU] 流 {stream_id} 已有发送端，拒绝新连接")
            return

        self.streams[stream_id]['sender'] = websocket
        self.streams[stream_id]['retransmit_buffer'].clear()
        self.streams[stream_id]['stats']['start_time'] = time.time()
        receiver_count = len(self.streams[stream_id]['receivers'])
        print(f"[SFU] 流 {stream_id} 发送端已连接，订阅者数: {receiver_count}")

        try:
            async for message in websocket:
                if not isinstance(message, bytes):
                    continue

                header = self.parse_rtp_header(message)
                if header:
                    if header['pt'] == 96:
                        self.streams[stream_id]['stats']['video_packets'] += 1
                    elif header['pt'] == 97:
                        self.streams[stream_id]['stats']['audio_packets'] += 1
                    elif header['pt'] == 98:
                        self.streams[stream_id]['stats']['fec_packets'] += 1
                    self.streams[stream_id]['retransmit_buffer'].append(
                        (header['seq'], time.time(), bytes(message))
                    )

                for receiver in self.streams[stream_id]['receivers']:
                    try:
                        await receiver.send(bytes([stream_id]) + message)
                    except:
                        pass

        except websockets.exceptions.ConnectionClosed:
            pass
        finally:
            self.streams[stream_id]['sender'] = None
            print(f"[SFU] 流 {stream_id} 发送端已断开")

    async def handle_receiver(self, websocket):
        subscriptions: Set[int] = set()
        print(f"[SFU] 接收端已连接，等待订阅...")

        try:
            async for message in websocket:
                if not isinstance(message, bytes):
                    continue

                subscribe = self.is_subscribe_request(message)
                if subscribe:
                    stream_id, action = subscribe
                    if stream_id in self.streams:
                        if action == 1:
                            subscriptions.add(stream_id)
                            self.streams[stream_id]['receivers'].add(websocket)
                            print(f"[SFU] 接收端订阅流 {stream_id}，总订阅: {len(subscriptions)}")
                        else:
                            subscriptions.discard(stream_id)
                            self.streams[stream_id]['receivers'].discard(websocket)
                            print(f"[SFU] 接收端取消订阅流 {stream_id}，总订阅: {len(subscriptions)}")
                    continue

                nack = self.is_nack_request(message)
                if nack:
                    stream_id, lost_seqs = nack
                    if stream_id in self.streams and self.streams[stream_id]['sender']:
                        self.streams[stream_id]['stats']['retransmit_requests'] += len(lost_seqs)
                        retransmit_map = {seq: data for seq, _, data in self.streams[stream_id]['retransmit_buffer']}
                        for seq in lost_seqs:
                            if seq in retransmit_map:
                                try:
                                    await self.streams[stream_id]['sender'].send(retransmit_map[seq])
                                    self.streams[stream_id]['stats']['retransmit_sent'] += 1
                                except:
                                    pass
                    continue

                keyframe_stream = self.is_keyframe_request(message)
                if keyframe_stream and keyframe_stream in self.streams:
                    if self.streams[keyframe_stream]['sender']:
                        try:
                            await self.streams[keyframe_stream]['sender'].send(message)
                        except:
                            pass
                    continue

        except websockets.exceptions.ConnectionClosed:
            pass
        finally:
            for stream_id in subscriptions:
                self.streams[stream_id]['receivers'].discard(websocket)
            print(f"[SFU] 接收端已断开，清理订阅")

    async def handle_stats(self, websocket):
        stats = {
            'uptime': int(time.time() - self.start_time),
            'streams': {}
        }
        for stream_id in self.streams:
            stats['streams'][stream_id] = {
                'sender_connected': self.streams[stream_id]['sender'] is not None,
                'receiver_count': len(self.streams[stream_id]['receivers']),
                **self.streams[stream_id]['stats']
            }
        await websocket.send(json.dumps(stats))

    async def handle_http(self, path: str):
        if path == '/':
            path = '/index.html'
        
        file_path = None
        if path in ['/sender.html', '/receiver.html', '/receiver-vr.html', '/decoder-worker.js']:
            file_path = f'frontend{path}'
        elif path.startswith('/pkg/'):
            file_path = f'frontend{path}'
        
        if file_path:
            try:
                with open(file_path, 'rb') as f:
                    content = f.read()
                content_type = 'text/html; charset=utf-8'
                if file_path.endswith('.js'):
                    content_type = 'application/javascript'
                elif file_path.endswith('.wasm'):
                    content_type = 'application/wasm'
                elif file_path.endswith('.json'):
                    content_type = 'application/json'
                return websockets.http.Response(status=200, headers={'Content-Type': content_type}, body=content)
            except FileNotFoundError:
                return websockets.http.Response(status=404, body=b'Not Found')
        return None

    async def router(self, websocket, path: str):
        if path.startswith('/ws/send/'):
            try:
                stream_id = int(path.split('/')[-1])
                await self.handle_sender(websocket, stream_id)
            except ValueError:
                pass
        elif path == '/ws/receive':
            await self.handle_receiver(websocket)
        elif path == '/api/stats':
            await self.handle_stats(websocket)
        else:
            http_response = await self.handle_http(path)
            if http_response:
                return http_response

async def main():
    server = SFUServer()
    
    async def handler(websocket, path):
        await server.router(websocket, path)
    
    print("=" * 70)
    print("  SFU 流媒体服务器 - 支持 4 路推流 + VR 多屏展示")
    print("=" * 70)
    print("")
    print("  发送端地址:")
    for i in range(1, MAX_STREAMS + 1):
        print(f"    - 流 {i}: http://localhost:8080/sender.html?stream={i}")
    print("")
    print("  接收端地址:")
    print(f"    - 普通 4 屏: http://localhost:8080/receiver.html")
    print(f"    - VR 多屏:   http://localhost:8080/receiver-vr.html")
    print("")
    print("  WebSocket 端点:")
    for i in range(1, MAX_STREAMS + 1):
        print(f"    - 发送端 {i}: ws://localhost:8080/ws/send/{i}")
    print(f"    - 接收端:   ws://localhost:8080/ws/receive")
    print("")
    print("  支持功能:")
    print("    ✅ 最多 4 路视频推流")
    print("    ✅ 多路接收端订阅")
    print("    ✅ FEC 前向纠错 (PT=98)")
    print("    ✅ NACK 丢包重传")
    print("    ✅ 关键帧请求")
    print("    ✅ VR 多屏展示支持")
    print("")
    print("=" * 70)
    print("  服务器启动中，监听端口 8080...")
    print("=" * 70)
    print("")
    
    async with websockets.serve(handler, "0.0.0.0", 8080):
        await asyncio.Future()

if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        print("\n[服务器] 已停止")
    except Exception as e:
        print(f"\n[服务器] 错误: {e}")
        import traceback
        traceback.print_exc()
