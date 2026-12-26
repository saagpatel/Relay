package main

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"net"
	"net/netip"
	"strings"
	"testing"
	"testing/synctest"
	"time"
)

func mustHex(t testing.TB, text string) []byte {
	t.Helper()
	raw, err := hex.DecodeString(text)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

// The transaction number, addresses and encoded values come from the published
// test vectors for STUN (RFC 5769, sections 2.2 and 2.3).
const stunVectorRequest = "00010000" + "2112a442" + "b7e7a701bc34d686fa87dfae"

func TestStunReplyMatchesPublishedVectors(t *testing.T) {
	tests := []struct{ name, from, attribute string }{
		{"IPv4", "192.0.2.1:32853", "0020" + "0008" + "0001a147" + "e112a643"},
		{"IPv4 on an IPv6 socket", "[::ffff:192.0.2.1]:32853", "0020" + "0008" + "0001a147" + "e112a643"},
		{"IPv6", "[2001:db8:1234:5678:11:2233:4455:6677]:32853", "0020" + "0014" + "0002a147" + "0113a9faa5d3f179bc25f4b5bed2b9d9"},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			request := mustHex(t, stunVectorRequest)
			got := stunReply(request, netip.MustParseAddrPort(test.from))
			if len(got) < stunHeaderBytes {
				t.Fatalf("no usable reply: %x", got)
			}
			if head := mustHex(t, "0101"); !bytes.Equal(got[:2], head) {
				t.Fatalf("expected a success reply, got %x", got[:2])
			}
			if size := int(binary.BigEndian.Uint16(got[2:])); size != len(got)-stunHeaderBytes {
				t.Fatalf("reply says %d bytes follow, %d do", size, len(got)-stunHeaderBytes)
			}
			if !bytes.Equal(got[4:20], request[4:20]) {
				t.Fatal("reply must repeat the cookie and the request's number")
			}
			if want := mustHex(t, test.attribute); !bytes.Equal(got[20:], want) {
				t.Fatalf("address attribute:\n got %x\nwant %x", got[20:], want)
			}
			if !bytes.Equal(request, mustHex(t, stunVectorRequest)) {
				t.Fatal("the request was changed")
			}
		})
	}
}

func TestStunReplyIgnoresEverythingElse(t *testing.T) {
	from := netip.MustParseAddrPort("192.0.2.1:32853")
	tests := map[string]string{
		"empty":                 "",
		"cut short":             stunVectorRequest[:38],
		"wrong cookie":          "00010000" + "2112a443" + "b7e7a701bc34d686fa87dfae",
		"a reply":               "01010000" + "2112a442" + "b7e7a701bc34d686fa87dfae",
		"another method":        "00030000" + "2112a442" + "b7e7a701bc34d686fa87dfae",
		"length too long":       "00010008" + "2112a442" + "b7e7a701bc34d686fa87dfae" + "00000000",
		"length too short":      "00010000" + "2112a442" + "b7e7a701bc34d686fa87dfae" + "00000000",
		"length not a multiple": "00010002" + "2112a442" + "b7e7a701bc34d686fa87dfae" + "0000",
		"a QUIC packet":         "c000000001" + "08b7e7a701bc34d686" + "00004482" + "00000000000000000000",
	}
	for name, packet := range tests {
		if got := stunReply(mustHex(t, packet), from); got != nil {
			t.Errorf("%s: expected silence, got %x", name, got)
		}
	}
	if stunReply(mustHex(t, stunVectorRequest), netip.AddrPort{}) != nil {
		t.Error("a packet without a source must get no reply")
	}
}

func FuzzStunReply(f *testing.F) {
	f.Add(mustHex(f, stunVectorRequest))
	f.Add([]byte{0, 1, 0, 0})
	from := netip.MustParseAddrPort("[2001:db8::1]:443")
	f.Fuzz(func(t *testing.T, packet []byte) {
		if reply := stunReply(packet, from); reply != nil && (len(packet) < stunHeaderBytes || len(reply) > max(44, len(packet)+32)) {
			t.Fatalf("%d bytes for %d", len(reply), len(packet))
		}
	})
}

func TestAddressLimiter(t *testing.T) {
	const anHour = time.Hour // the window ends only when the test says so
	ask := func(l *addressLimiter, source string, want bool) {
		t.Helper()
		if got := l.allow(netip.MustParseAddr(source)); got != want {
			t.Fatalf("%s: allowed %v, want %v", source, got, want)
		}
	}

	t.Run("each source has its own number", func(t *testing.T) {
		l := newAddressLimiter(2, 100)
		l.window = anHour
		ask(l, "192.0.2.1", true)
		ask(l, "192.0.2.1", true)
		ask(l, "192.0.2.1", false)
		ask(l, "192.0.2.2", true)
		if l.allow(netip.Addr{}) {
			t.Fatal("an unknown source must not be answered")
		}
	})
	t.Run("an IPv6 home is one source", func(t *testing.T) {
		l := newAddressLimiter(2, 100)
		l.window = anHour
		ask(l, "2001:db8:0:1::1", true)
		ask(l, "2001:db8:0:1::ffff:1", true)
		ask(l, "2001:db8:0:1::3", false)
		ask(l, "2001:db8:0:2::1", true)
	})
	t.Run("all sources together have a number too", func(t *testing.T) {
		l := newAddressLimiter(2, 3)
		l.window = anHour
		ask(l, "192.0.2.1", true)
		ask(l, "192.0.2.2", true)
		ask(l, "192.0.2.3", true)
		ask(l, "192.0.2.4", false)
	})
	t.Run("a window that ends forgets its sources, asked again or not", func(t *testing.T) {
		l := newAddressLimiter(1, 1)
		l.window = 20 * time.Millisecond
		ask(l, "192.0.2.1", true)
		kept := func() int {
			l.mu.Lock()
			defer l.mu.Unlock()
			return len(l.bySource)
		}
		for end := time.Now().Add(5 * time.Second); kept() != 0; time.Sleep(5 * time.Millisecond) {
			if time.Now().After(end) {
				t.Fatal("the address was still held after the window")
			}
		}
		ask(l, "192.0.2.1", true)
	})
	t.Run("the end of an old window does not touch the next", func(t *testing.T) {
		l := newAddressLimiter(1, 100)
		l.window = anHour
		ask(l, "192.0.2.1", true)
		l.end(1)
		ask(l, "192.0.2.1", true)
		l.end(1)
		ask(l, "192.0.2.1", false)
	})
}

func TestResponderAddresses(t *testing.T) {
	var own []net.Addr
	for _, text := range []string{"192.0.2.7/24", "2001:db8::7/64"} {
		ip, network, err := net.ParseCIDR(text)
		if err != nil {
			t.Fatal(err)
		}
		own = append(own, &net.IPNet{IP: ip, Mask: network.Mask})
	}
	got, err := responderAddresses("192.0.2.7:3478, [2001:db8::7]:3479,127.0.0.1:3478", own)
	if err != nil || len(got) != 3 || got[0].String() != "192.0.2.7:3478" || got[1].String() != "[2001:db8::7]:3479" {
		t.Fatalf("got %v, %v", got, err)
	}
	for _, setting := range []string{
		":3478", "0.0.0.0:3478", "[::]:3478", "[::ffff:0.0.0.0]:3478", // every address
		"224.0.0.1:3478", "[ff02::1]:3478", "255.255.255.255:3478", "192.0.2.255:3478", // many at once
		"192.0.2.8:3478", // another machine
		"192.0.2.7:0", "192.0.2.7", "192.0.2.7:3478,", "192.0.2.7:3478,:3478",
	} {
		if got, err := responderAddresses(setting, own); err == nil {
			t.Errorf("%q must be refused, got %v", setting, got)
		}
	}
}

// freeAddresses returns loopback addresses with a port that was free just now.
func freeAddresses(t *testing.T) (free []string) {
	t.Helper()
	for _, local := range []string{"127.0.0.1:0", "[::1]:0"} {
		taken, err := net.ListenUDP("udp", net.UDPAddrFromAddrPort(netip.MustParseAddrPort(local)))
		if err != nil {
			t.Logf("this machine has no %s: %v", local, err)
			continue
		}
		free = append(free, taken.LocalAddr().String())
		_ = taken.Close()
	}
	return free
}

// The whole way from the setting to an answer, for each address in it.
func TestTheSettingOpensEveryAddressInIt(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	free := freeAddresses(t)
	err := startAddressResponder(ctx, strings.Join(free, ","))
	for try := 0; err != nil && try < 5; try++ { // another program was quicker
		free = freeAddresses(t)
		err = startAddressResponder(ctx, strings.Join(free, ","))
	}
	if err != nil {
		t.Fatal(err)
	}
	for _, address := range free {
		client, err := net.Dial("udp", address)
		if err != nil {
			t.Fatal(err)
		}
		_, _ = client.Write(mustHex(t, stunVectorRequest))
		_ = client.SetReadDeadline(time.Now().Add(2 * time.Second))
		if _, err := client.Read(make([]byte, 128)); err != nil {
			t.Errorf("no answer from %s: %v", address, err)
		}
		_ = client.Close()
	}
}

func TestAStartThatFailsLeavesNoPortTaken(t *testing.T) {
	taken, err := net.ListenUDP("udp", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer taken.Close()
	free := freeAddresses(t)[0]
	if err := startAddressResponder(context.Background(), free+","+taken.LocalAddr().String()); err == nil {
		t.Fatal("a port that is taken must stop the start")
	}
	again, err := net.ListenPacket("udp", free)
	if err != nil {
		t.Fatalf("the first address is still taken: %v", err)
	}
	_ = again.Close()
}

func TestStunReplyRefusesWhatItDoesNotUnderstand(t *testing.T) {
	from := netip.MustParseAddrPort("192.0.2.1:32853")
	request := func(attributes string) []byte {
		body := mustHex(t, attributes)
		packet := append(mustHex(t, stunVectorRequest), body...)
		binary.BigEndian.PutUint16(packet[2:], uint16(len(body)))
		return packet
	}
	const (
		optional   = "8022" + "0003" + "61626300" // SOFTWARE "abc", padded
		required   = "0003" + "0004" + "00000006" // CHANGE-REQUEST
		alsoNeeded = "0024" + "0004" + "6e7f1eff" // PRIORITY
	)
	if got := stunReply(request(optional), from); len(got) < 2 || !bytes.Equal(got[:2], mustHex(t, "0101")) {
		t.Errorf("an optional attribute must not stop the answer, got %x", got)
	}
	for attributes, unknown := range map[string]string{
		required:                         "000a" + "0002" + "00030000",
		optional + required:              "000a" + "0002" + "00030000",
		required + optional + alsoNeeded: "000a" + "0004" + "00030024",
	} {
		asked := request(attributes)
		got := stunReply(asked, from)
		want := append(mustHex(t, "0111"), 0, byte(28+len(unknown)/2))
		want = append(want, asked[4:20]...)
		want = append(want, mustHex(t, "0009"+"0015"+"00000414"+hex.EncodeToString([]byte("Unknown Attribute"))+"000000"+unknown)...)
		if !bytes.Equal(got, want) {
			t.Errorf("%s:\n got %x\nwant %x", attributes, got, want)
		}
	}
	for _, cut := range []string{"0003" + "0008" + "00000006", "8022" + "0005" + "61626364", "0003ffff"} {
		if got := stunReply(request(cut), from); got != nil {
			t.Errorf("%s runs past the end and must get no reply, got %x", cut, got)
		}
	}
}

func TestAddressResponderOverRealSockets(t *testing.T) {
	for _, local := range []string{"127.0.0.1:0", "[::1]:0"} {
		t.Run(local, func(t *testing.T) {
			conn, err := net.ListenUDP("udp", net.UDPAddrFromAddrPort(netip.MustParseAddrPort(local)))
			if err != nil {
				t.Skipf("this machine has no %s: %v", local, err)
			}
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			ended := make(chan error, 1)
			limiter := newAddressLimiter(4, 100)
			limiter.window = time.Minute // longer than the test
			go func() { ended <- serveAddresses(ctx, conn, limiter) }()

			client, err := net.DialUDP("udp", nil, conn.LocalAddr().(*net.UDPAddr))
			if err != nil {
				t.Fatal(err)
			}
			defer client.Close()
			ask := func(packet []byte) []byte {
				t.Helper()
				if _, err := client.Write(packet); err != nil {
					t.Fatal(err)
				}
				_ = client.SetReadDeadline(time.Now().Add(2 * time.Second))
				reply := make([]byte, 128)
				n, err := client.Read(reply)
				if err != nil {
					return nil
				}
				return reply[:n]
			}

			request := mustHex(t, stunVectorRequest)
			me := client.LocalAddr().(*net.UDPAddr).AddrPort()
			if got, want := ask(request), stunReply(request, me); !bytes.Equal(got, want) {
				t.Fatalf("got %x, want %x", got, want)
			}
			// One optional attribute that fills the request up to a size.
			filled := func(size int) []byte {
				packet := append(mustHex(t, stunVectorRequest), 0x80, 0x22)
				packet = binary.BigEndian.AppendUint16(packet, uint16(size-24))
				packet = append(packet, make([]byte, size-24)...)
				binary.BigEndian.PutUint16(packet[2:], uint16(size-20))
				return packet
			}
			largest := filled(1232)
			if got, want := ask(largest), stunReply(largest, me); want == nil || !bytes.Equal(got, want) {
				t.Fatalf("the largest request: got %x, want %x", got, want)
			}
			oversized := filled(1236)
			for range 2 * stunReadAttempts {
				if _, err := client.Write(oversized); err != nil {
					t.Fatal(err)
				}
			}
			_ = client.SetReadDeadline(time.Now().Add(100 * time.Millisecond))
			if n, err := client.Read(make([]byte, 128)); err == nil {
				t.Fatalf("expected silence for oversized requests, got %d bytes", n)
			}
			// The limit here is four answers, and two have been given. All
			// requests go out at once, well inside the same window.
			for range 5 {
				if _, err := client.Write(request); err != nil {
					t.Fatal(err)
				}
			}
			answers := 0
			for wait := 2 * time.Second; ; answers++ {
				if answers == 2 {
					wait = 100 * time.Millisecond
				}
				_ = client.SetReadDeadline(time.Now().Add(wait))
				if _, err := client.Read(make([]byte, 128)); err != nil {
					break
				}
			}
			if answers != 2 {
				t.Fatalf("expected two more answers before the limit, got %d", answers)
			}

			cancel()
			select {
			case err := <-ended:
				if err != nil {
					t.Fatalf("expected a quiet end, got %v", err)
				}
			case <-time.After(2 * time.Second):
				t.Fatal("the responder did not stop")
			}
		})
	}
}

func TestAddressResponderIsOffWithoutAnAddress(t *testing.T) {
	if err := startAddressResponder(context.Background(), ""); err != nil {
		t.Fatal(err)
	}
	if err := startAddressResponder(context.Background(), "not an address"); err == nil {
		t.Fatal("expected an error for an address that cannot be used")
	}
}

// flakyConn fails almost too often, delivers one request, then only fails.
type flakyConn struct {
	reads   int
	request []byte
	room    int
	replies int
	closed  bool
}

func (c *flakyConn) ReadFromUDPAddrPort(b []byte) (int, netip.AddrPort, error) {
	c.reads++
	c.room = len(b)
	if c.reads != stunReadAttempts {
		return 0, netip.AddrPort{}, errors.New("no buffer space available")
	}
	return copy(b, c.request), netip.MustParseAddrPort("192.0.2.1:32853"), nil
}

func (c *flakyConn) WriteToUDPAddrPort(b []byte, _ netip.AddrPort) (int, error) {
	c.replies++
	return len(b), nil
}

func (c *flakyConn) Close() error {
	c.closed = true
	return nil
}

func TestAFailedReadDoesNotEndTheService(t *testing.T) {
	// Only the fake socket is involved. Count both runs of failed reads
	// without making the suite sleep through each retry.
	synctest.Test(t, func(t *testing.T) {
		started := time.Now()
		conn := &flakyConn{request: mustHex(t, stunVectorRequest)}
		err := serveAddresses(context.Background(), conn, newAddressLimiter(3, 100))
		if conn.replies != 1 {
			t.Fatalf("expected an answer after the failed reads, got %d", conn.replies)
		}
		// A read that works starts the count again.
		if conn.reads != 2*stunReadAttempts {
			t.Fatalf("expected the end after %d reads, got %d", 2*stunReadAttempts, conn.reads)
		}
		if err == nil || !strings.Contains(err.Error(), "20 reads in a row failed") {
			t.Fatalf("a socket that keeps failing must be reported, got %v", err)
		}
		if !conn.closed {
			t.Fatal("the port must not stay taken with nobody reading")
		}
		if conn.room < 65507 {
			t.Fatalf("there must be room for any datagram, or Windows reports a failed read: %d", conn.room)
		}
		want := 2 * 19 * 50 * time.Millisecond
		if elapsed := time.Since(started); elapsed != want {
			t.Fatalf("retry pauses took %v, want %v", elapsed, want)
		}
	})
}

// The numbers that docs/SELF_HOSTING.md promises.
func TestDocumentedLimits(t *testing.T) {
	if stunRepliesPerSource != 10 || stunRepliesInAll != 2000 || newAddressLimiter(1, 1).window != time.Second {
		t.Fatal("change docs/SELF_HOSTING.md together with these numbers")
	}
}
