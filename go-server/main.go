package main

import (
	"log"
	"net/http"
	"sync"
	"time"

	"github.com/gorilla/websocket"
)

var upgrader = websocket.Upgrader{
	CheckOrigin: func(r *http.Request) bool {
		return true
	},
	ReadBufferSize:  65536,
	WriteBufferSize: 65536,
}

const (
	MaxRetransmitBuffer = 200
	RetransmitTimeout   = 500 * time.Millisecond
	NACKMaxRequests     = 3
)

type PacketBuffer struct {
	data      []byte
	timestamp time.Time
}

type StreamServer struct {
	sender       *websocket.Conn
	receiver     *websocket.Conn
	senderMu     sync.RWMutex
	receiverMu   sync.RWMutex
	retransmit   map[uint16]PacketBuffer
	retransmitMu sync.RWMutex
	stats        ServerStats
	statsMu      sync.RWMutex
}

type ServerStats struct {
	VideoPacketsSent   uint64
	AudioPacketsSent   uint64
	FECPacketsSent     uint64
	RetransmitSent     uint64
	NACKReceived       uint64
	VideoBytesSent     uint64
	AudioBytesSent     uint64
}

func NewStreamServer() *StreamServer {
	return &StreamServer{
		retransmit: make(map[uint16]PacketBuffer),
	}
}

func (ss *StreamServer) parseRTPHeader(data []byte) (seq uint16, ts uint32, ssrc uint32, pt uint8, ok bool) {
	if len(data) < 18 {
		return 0, 0, 0, 0, false
	}

	if data[0] != 0x01 {
		return 0, 0, 0, 0, false
	}

	pt = data[1]
	seq = uint16(data[2])<<8 | uint16(data[3])
	ts = uint32(data[4])<<24 | uint32(data[5])<<16 | uint32(data[6])<<8 | uint32(data[7])
	ssrc = uint32(data[8])<<24 | uint32(data[9])<<16 | uint32(data[10])<<8 | uint32(data[11])

	return seq, ts, ssrc, pt, true
}

func (ss *StreamServer) isRetransmitRequest(data []byte) ([]uint16, bool) {
	if len(data) < 5 {
		return nil, false
	}

	if data[0] != 0x02 {
		return nil, false
	}

	if data[1] != 0x01 {
		return nil, false
	}

	count := int(data[2])
	if count == 0 || len(data) < 3+count*2 {
		return nil, false
	}

	seqs := make([]uint16, count)
	for i := 0; i < count; i++ {
		idx := 3 + i*2
		seqs[i] = uint16(data[idx])<<8 | uint16(data[idx+1])
	}

	return seqs, true
}

func (ss *StreamServer) saveForRetransmit(seq uint16, data []byte) {
	ss.retransmitMu.Lock()
	defer ss.retransmitMu.Unlock()

	ss.retransmit[seq] = PacketBuffer{
		data:      data,
		timestamp: time.Now(),
	}

	if len(ss.retransmit) > MaxRetransmitBuffer {
		oldest := time.Now()
		var oldestSeq uint16
		for s, p := range ss.retransmit {
			if p.timestamp.Before(oldest) {
				oldest = p.timestamp
				oldestSeq = s
			}
		}
		delete(ss.retransmit, oldestSeq)
	}
}

func (ss *StreamServer) cleanupOldRetransmit() {
	ss.retransmitMu.Lock()
	defer ss.retransmitMu.Unlock()

	cutoff := time.Now().Add(-3 * time.Second)
	for seq, pkt := range ss.retransmit {
		if pkt.timestamp.Before(cutoff) {
			delete(ss.retransmit, seq)
		}
	}
}

func (ss *StreamServer) handleRetransmit(conn *websocket.Conn, lostSeqs []uint16) {
	ss.statsMu.Lock()
	ss.stats.NACKReceived += uint64(len(lostSeqs))
	ss.statsMu.Unlock()

	for _, seq := range lostSeqs {
		ss.retransmitMu.RLock()
		pkt, ok := ss.retransmit[seq]
		ss.retransmitMu.RUnlock()

		if ok {
			if err := conn.WriteMessage(websocket.BinaryMessage, pkt.data); err == nil {
				ss.statsMu.Lock()
				ss.stats.RetransmitSent++
				ss.statsMu.Unlock()
			}
		}
	}
}

func (ss *StreamServer) updateStats(pt uint8, bytes int) {
	ss.statsMu.Lock()
	defer ss.statsMu.Unlock()

	switch pt {
	case 96:
		ss.stats.VideoPacketsSent++
		ss.stats.VideoBytesSent += uint64(bytes)
	case 97:
		ss.stats.AudioPacketsSent++
		ss.stats.AudioBytesSent += uint64(bytes)
	case 98:
		ss.stats.FECPacketsSent++
	}
}

func (ss *StreamServer) forwardToReceiver(data []byte) {
	ss.receiverMu.RLock()
	receiver := ss.receiver
	ss.receiverMu.RUnlock()

	if receiver != nil {
		if err := receiver.WriteMessage(websocket.BinaryMessage, data); err != nil {
			log.Printf("Failed to forward to receiver: %v", err)
			ss.receiverMu.Lock()
			ss.receiver = nil
			ss.receiverMu.Unlock()
		} else {
			if _, _, _, pt, ok := ss.parseRTPHeader(data); ok {
				ss.updateStats(pt, len(data))
			}
		}
	}
}

func (ss *StreamServer) handleSender(w http.ResponseWriter, r *http.Request) {
	conn, err := upgrader.Upgrade(w, r, nil)
	if err != nil {
		log.Printf("Sender upgrade error: %v", err)
		return
	}
	defer conn.Close()

	ss.senderMu.Lock()
	if ss.sender != nil {
		log.Println("Closing existing sender connection")
		ss.sender.Close()
	}
	ss.sender = conn
	ss.senderMu.Unlock()

	log.Println("Sender connected")

	cleanupTicker := time.NewTicker(1 * time.Second)
	defer cleanupTicker.Stop()

	go func() {
		for range cleanupTicker.C {
			ss.cleanupOldRetransmit()
		}
	}()

	for {
		messageType, data, err := conn.ReadMessage()
		if err != nil {
			log.Printf("Sender read error: %v", err)
			break
		}

		if messageType != websocket.BinaryMessage || len(data) == 0 {
			continue
		}

		if lostSeqs, ok := ss.isRetransmitRequest(data); ok {
			go ss.handleRetransmit(conn, lostSeqs)
			continue
		}

		if seq, _, _, pt, ok := ss.parseRTPHeader(data); ok {
			if pt == 96 || pt == 97 || pt == 98 {
				ss.saveForRetransmit(seq, data)
			}
		}

		ss.forwardToReceiver(data)
	}

	ss.senderMu.Lock()
	ss.sender = nil
	ss.senderMu.Unlock()
	log.Println("Sender disconnected")
}

func (ss *StreamServer) handleReceiver(w http.ResponseWriter, r *http.Request) {
	conn, err := upgrader.Upgrade(w, r, nil)
	if err != nil {
		log.Printf("Receiver upgrade error: %v", err)
		return
	}
	defer conn.Close()

	ss.receiverMu.Lock()
	if ss.receiver != nil {
		log.Println("Closing existing receiver connection")
		ss.receiver.Close()
	}
	ss.receiver = conn
	ss.receiverMu.Unlock()

	log.Println("Receiver connected")

	for {
		messageType, data, err := conn.ReadMessage()
		if err != nil {
			log.Printf("Receiver read error: %v", err)
			break
		}

		if messageType == websocket.BinaryMessage && len(data) > 0 {
			if lostSeqs, ok := ss.isRetransmitRequest(data); ok {
				ss.senderMu.RLock()
				sender := ss.sender
				ss.senderMu.RUnlock()

				if sender != nil {
					if err := sender.WriteMessage(websocket.BinaryMessage, data); err != nil {
						log.Printf("Failed to forward NACK to sender: %v", err)
					}
				}
			}
		}
	}

	ss.receiverMu.Lock()
	ss.receiver = nil
	ss.receiverMu.Unlock()
	log.Println("Receiver disconnected")
}

func (ss *StreamServer) handleStats(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Access-Control-Allow-Origin", "*")

	ss.statsMu.RLock()
	defer ss.statsMu.RUnlock()

	ss.retransmitMu.RLock()
	retransmitCount := len(ss.retransmit)
	ss.retransmitMu.RUnlock()

	w.Write([]byte(`{`))
	w.Write([]byte(`"video_packets": ` + itoa(ss.stats.VideoPacketsSent) + `,`))
	w.Write([]byte(`"audio_packets": ` + itoa(ss.stats.AudioPacketsSent) + `,`))
	w.Write([]byte(`"fec_packets": ` + itoa(ss.stats.FECPacketsSent) + `,`))
	w.Write([]byte(`"retransmit_sent": ` + itoa(ss.stats.RetransmitSent) + `,`))
	w.Write([]byte(`"nack_received": ` + itoa(ss.stats.NACKReceived) + `,`))
	w.Write([]byte(`"video_bytes": ` + itoa(ss.stats.VideoBytesSent) + `,`))
	w.Write([]byte(`"audio_bytes": ` + itoa(ss.stats.AudioBytesSent) + `,`))
	w.Write([]byte(`"retransmit_buffer": ` + itoa(uint64(retransmitCount))))
	w.Write([]byte(`}`))
}

func itoa(n uint64) string {
	if n == 0 {
		return "0"
	}
	var buf [20]byte
	i := len(buf)
	for n > 0 {
		i--
		buf[i] = byte(n%10) + '0'
		n /= 10
	}
	return string(buf[i:])
}

func main() {
	server := NewStreamServer()

	http.HandleFunc("/ws/send", server.handleSender)
	http.HandleFunc("/ws/receive", server.handleReceiver)
	http.HandleFunc("/api/stats", server.handleStats)

	fs := http.FileServer(http.Dir("../frontend"))
	http.Handle("/", fs)

	log.Println("Server starting on :8080")
	log.Println("Sender page: http://localhost:8080/sender.html")
	log.Println("Receiver page: http://localhost:8080/receiver.html")
	log.Println("Stats API: http://localhost:8080/api/stats")

	if err := http.ListenAndServe(":8080", nil); err != nil {
		log.Fatalf("Server error: %v", err)
	}
}
