// Package main is Yard's binding over tsnet, built as a C archive (sharing spec §6, §9). It
// only wraps tsnet: start a node from a state blob, report its status, hand over persisted
// state when asked, listen, accept a connection as a file descriptor, log out, close. It
// never calls back into Rust; Rust polls. Everything else is Rust's.
package main

/*
#include <stdint.h>
#include <stdlib.h>
*/
import "C"

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"sync"
	"syscall"
	"time"
	"unsafe"

	"tailscale.com/tsnet"
)

type node struct {
	srv   *tsnet.Server
	store *store
}

var (
	mu        sync.Mutex
	nodes     = map[int64]*node{}
	listeners = map[int64]net.Listener{}
	nextID    int64
	lastErr   string
)

func fail(err error) {
	mu.Lock()
	lastErr = err.Error()
	mu.Unlock()
}

func register(n *node, l net.Listener) int64 {
	mu.Lock()
	defer mu.Unlock()
	nextID++
	if n != nil {
		nodes[nextID] = n
	} else {
		listeners[nextID] = l
	}
	return nextID
}

func lookup(h C.int64_t) (*node, error) {
	mu.Lock()
	defer mu.Unlock()
	n, ok := nodes[int64(h)]
	if !ok {
		return nil, errors.New("no such node")
	}
	return n, nil
}

//export ytn_start
func ytn_start(hostname, dir *C.char, udpPort C.uint16_t, state *C.uint8_t, n C.size_t) C.int64_t {
	host := C.GoString(hostname)
	if host == "" {
		fail(errors.New("the device's hostname is empty"))
		return 0
	}
	var blob []byte
	if state != nil && n > 0 {
		blob = C.GoBytes(unsafe.Pointer(state), C.int(n))
	}
	st, err := newStore(blob)
	if err != nil {
		fail(err)
		return 0
	}
	srv := &tsnet.Server{
		Hostname: host,
		Dir:      C.GoString(dir),
		Port:     uint16(udpPort),
		Store:    st,
		Logf:     logf,
		UserLogf: logf,
	}
	if err := srv.Start(); err != nil {
		fail(err)
		return 0
	}
	return C.int64_t(register(&node{srv: srv, store: st}, nil))
}

type status struct {
	BackendState string  `json:"backend_state"`
	AuthURL      string  `json:"auth_url"`
	DNSName      string  `json:"dns_name"`
	KeyExpiry    *string `json:"key_expiry"`
}

//export ytn_status
func ytn_status(h C.int64_t) *C.char {
	n, err := lookup(h)
	if err != nil {
		fail(err)
		return nil
	}
	lc, err := n.srv.LocalClient()
	if err != nil {
		fail(err)
		return nil
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	st, err := lc.StatusWithoutPeers(ctx)
	if err != nil {
		fail(err)
		return nil
	}
	out := status{BackendState: st.BackendState, AuthURL: st.AuthURL}
	if st.Self != nil {
		out.DNSName = st.Self.DNSName
		if st.Self.KeyExpiry != nil {
			t := st.Self.KeyExpiry.UTC().Format(time.RFC3339)
			out.KeyExpiry = &t
		}
	}
	js, err := json.Marshal(out)
	if err != nil {
		fail(err)
		return nil
	}
	return C.CString(string(js))
}

//export ytn_take_persist
func ytn_take_persist(h C.int64_t, after C.uint64_t, out **C.uint8_t, n *C.size_t, seq *C.uint64_t) C.int {
	nd, err := lookup(h)
	if err != nil {
		fail(err)
		return -1
	}
	s, blob := nd.store.snapshot()
	if s <= uint64(after) || blob == nil {
		return 0
	}
	*out = (*C.uint8_t)(C.CBytes(blob))
	*n = C.size_t(len(blob))
	*seq = C.uint64_t(s)
	return 1
}

//export ytn_listen
func ytn_listen(h C.int64_t, port C.uint16_t, useTLS C.int) C.int64_t {
	n, err := lookup(h)
	if err != nil {
		fail(err)
		return 0
	}
	addr := fmt.Sprintf(":%d", uint16(port))
	var l net.Listener
	if useTLS != 0 {
		l, err = n.srv.ListenTLS("tcp", addr)
	} else {
		l, err = n.srv.Listen("tcp", addr)
	}
	if err != nil {
		fail(err)
		return 0
	}
	return C.int64_t(register(nil, l))
}

// ytn_accept blocks for the next connection and hands Rust one end of a socketpair whose
// other end Go splices to it, so Rust reads and writes plain bytes (TLS already ended).
//
//export ytn_accept
func ytn_accept(id C.int64_t, fd *C.int, remote **C.char) C.int {
	mu.Lock()
	l, ok := listeners[int64(id)]
	mu.Unlock()
	if !ok {
		fail(errors.New("no such listener"))
		return -1
	}
	conn, err := l.Accept()
	if err != nil {
		fail(err)
		return -1
	}
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM, 0)
	if err != nil {
		conn.Close()
		fail(err)
		return -1
	}
	syscall.CloseOnExec(fds[0])
	syscall.CloseOnExec(fds[1])
	f := os.NewFile(uintptr(fds[1]), "splice")
	ours, err := net.FileConn(f)
	f.Close()
	if err != nil {
		syscall.Close(fds[0])
		conn.Close()
		fail(err)
		return -1
	}
	go splice(conn, ours)
	*fd = C.int(fds[0])
	*remote = C.CString(conn.RemoteAddr().String())
	return 0
}

func splice(a, b net.Conn) {
	done := make(chan struct{}, 2)
	half := func(dst, src net.Conn) {
		io.Copy(dst, src)
		if c, ok := dst.(interface{ CloseWrite() error }); ok {
			c.CloseWrite()
		} else {
			dst.Close()
		}
		done <- struct{}{}
	}
	go half(a, b)
	go half(b, a)
	<-done
	<-done
	a.Close()
	b.Close()
}

//export ytn_logout
func ytn_logout(h C.int64_t) C.int {
	n, err := lookup(h)
	if err != nil {
		fail(err)
		return -1
	}
	lc, err := n.srv.LocalClient()
	if err != nil {
		fail(err)
		return -1
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := lc.Logout(ctx); err != nil {
		fail(err)
		return -1
	}
	return 0
}

//export ytn_close
func ytn_close(h C.int64_t) {
	mu.Lock()
	n, ok := nodes[int64(h)]
	delete(nodes, int64(h))
	mu.Unlock()
	if ok {
		n.srv.Close()
	}
}

//export ytn_free
func ytn_free(p unsafe.Pointer) {
	C.free(p)
}

// ytn_last_error is the last failure's text, for the caller to free; empty when none.
//
//export ytn_last_error
func ytn_last_error() *C.char {
	mu.Lock()
	defer mu.Unlock()
	return C.CString(lastErr)
}

func main() {}
