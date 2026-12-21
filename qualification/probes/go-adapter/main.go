// A geo/2 protocol probe adapter in Go (plan R6: a JVM/Go protocol control
// probe before the adapter interface freezes). It speaks framed envelopes
// over stdio and offers the decisions of a tiny finite world: actor a0
// reads then writes key k, actor a1 writes k.
//
// Framing: a 4-byte big-endian length, then canonical JSON (geo/2
// envelope). Turn taking: every host frame (an envelope, or an empty frame
// that polls) is answered by zero or more envelopes and one empty frame.
// A `reset` envelope carries the context of the trial it begins; it is
// accepted when its generation exceeds the last one (the fence) and is
// answered with nothing, so it takes no sequence number of the trial.
//
// The adapter guards its commands like the Rust SessionGuard: another
// session, trial or generation is stale; a byte-identical retransmission
// is a duplicate without effect; a reused command id with other content is
// invalid; an out-of-order sequence is refused; a decision applies once,
// and only with an offered, eligible choice. Every settlement reports the
// accesses the step really made.
//
// -broken=double-dispatch dispatches a retransmitted permit again, and
// -broken=extra-settle settles every permit twice: conformance must reject
// both (Q19).
package main

import (
	"bufio"
	"encoding/binary"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"os"
	"strconv"
)

type step struct {
	op     string
	access string // read | write
}

var program = map[string][]step{
	"a0": {{"read", "read"}, {"write", "write"}},
	"a1": {{"write", "write"}},
}

var actors = []string{"a0", "a1"}

type adapter struct {
	broken     string
	session    string
	context    map[string]any
	generation uint64
	nextSeq    uint64
	outSeq     uint64
	stopped    bool
	seen       map[string][]byte
	offered    map[string]map[string]bool
	applied    map[string]string
	permits    map[string][2]string // command -> (decision, choice)
	pc         map[string]int
	open       string
	decisions  int
	out        [][]byte
}

func readFrame(r io.Reader) ([]byte, error) {
	var n [4]byte
	if _, err := io.ReadFull(r, n[:]); err != nil {
		return nil, err
	}
	size := binary.BigEndian.Uint32(n[:])
	if size > 1<<20 {
		return nil, fmt.Errorf("frame of %d bytes exceeds limit", size)
	}
	b := make([]byte, size)
	_, err := io.ReadFull(r, b)
	return b, err
}

func writeFrame(w *bufio.Writer, b []byte) {
	var n [4]byte
	binary.BigEndian.PutUint32(n[:], uint32(len(b)))
	w.Write(n[:])
	w.Write(b)
}

func str(v any) string {
	s, _ := v.(string)
	return s
}

func (a *adapter) emit(body map[string]any) {
	env := map[string]any{
		"protocol": "geo/2",
		"session":  a.session,
		"context":  a.context,
		"seq":      strconv.FormatUint(a.outSeq, 10),
		"command":  "go-" + strconv.FormatUint(a.outSeq, 10),
		"body":     body,
	}
	a.outSeq++
	b, err := json.Marshal(env)
	if err != nil {
		panic(err)
	}
	a.out = append(a.out, b)
}

func (a *adapter) ack(of, status, detail string) {
	body := map[string]any{"kind": "ack", "of": of, "status": status}
	if detail != "" {
		body["detail"] = detail
	}
	a.emit(body)
}

func footprint(access string) map[string]any {
	return map[string]any{
		"ns":     "state",
		"access": access,
		"scope":  map[string]any{"kind": "exact", "keys": [][]any{{[]any{"str", "k"}}}},
	}
}

func altID(actor string, k int) string {
	return fmt.Sprintf("%s/%d", actor, k+1)
}

// Offer every actor's next step, unless a decision is open or none is left.
func (a *adapter) offer() {
	if a.open != "" || a.stopped {
		return
	}
	eligible := []any{}
	ids := map[string]bool{}
	for _, act := range actors {
		k := a.pc[act]
		if k >= len(program[act]) {
			continue
		}
		s := program[act][k]
		id := altID(act, k)
		ids[id] = true
		eligible = append(eligible, map[string]any{
			"id":         id,
			"op":         map[string]any{"boundary": "custom", "name": s.op},
			"actor":      act,
			"footprints": []any{footprint(s.access)},
			"enabled_by": []any{},
		})
	}
	if len(eligible) == 0 {
		return
	}
	a.decisions++
	d := fmt.Sprintf("g%d.d%d", a.generation, a.decisions)
	a.offered[d] = ids
	a.open = d
	a.emit(map[string]any{"kind": "offer", "decision": map[string]any{
		"id": d, "context": a.context, "trigger": fmt.Sprintf("%d actor(s) ready", len(eligible)),
		"eligible": eligible, "excluded": map[string]any{},
	}})
}

// Dispatch a permitted step: acknowledge, run it, settle with its accesses.
func (a *adapter) dispatch(cmd, decision, choice string) {
	a.ack(cmd, "applied", "")
	var act string
	var k int
	fmt.Sscanf(choice, "%2s/%d", &act, &k)
	s := program[act][k-1]
	if a.pc[act] == k-1 {
		a.pc[act] = k
	}
	settle := map[string]any{
		"kind": "settle", "decision": decision, "choice": choice, "phase": "committed",
		"accesses": []any{footprint(s.access)},
	}
	a.emit(settle)
	if a.broken == "extra-settle" {
		a.emit(settle)
	}
}

func (a *adapter) handle(frame []byte) {
	var env map[string]any
	if err := json.Unmarshal(frame, &env); err != nil {
		return
	}
	body, _ := env["body"].(map[string]any)
	cmd := str(env["command"])
	ctx, _ := env["context"].(map[string]any)
	if str(body["kind"]) == "reset" {
		g, _ := strconv.ParseUint(str(body["generation"]), 10, 64)
		if g <= a.generation || str(ctx["generation"]) != str(body["generation"]) {
			a.ack(cmd, "rejected_stale", fmt.Sprintf("reset to generation %d not after %d", g, a.generation))
			return
		}
		a.session, a.context, a.generation = str(env["session"]), ctx, g
		a.nextSeq, a.outSeq, a.stopped, a.open, a.decisions = 0, 0, false, "", 0
		a.seen, a.offered, a.applied, a.permits = map[string][]byte{}, map[string]map[string]bool{}, map[string]string{}, map[string][2]string{}
		a.pc = map[string]int{}
		return
	}
	cb, _ := json.Marshal(ctx)
	mine, _ := json.Marshal(a.context)
	if str(env["session"]) != a.session || string(cb) != string(mine) {
		a.ack(cmd, "rejected_stale", "envelope for another session or trial")
		return
	}
	if prev, ok := a.seen[cmd]; ok {
		if string(prev) != string(frame) {
			a.ack(cmd, "rejected_invalid", "command id reused with different content")
			return
		}
		a.ack(cmd, "duplicate", "already received")
		if p, ok := a.permits[cmd]; ok && a.broken == "double-dispatch" {
			a.dispatch(cmd, p[0], p[1])
		}
		return
	}
	seq, _ := strconv.ParseUint(str(env["seq"]), 10, 64)
	if seq != a.nextSeq {
		a.ack(cmd, "rejected_out_of_order", fmt.Sprintf("expected seq %d, got %d", a.nextSeq, seq))
		return
	}
	if a.stopped {
		a.ack(cmd, "rejected_stale", "session stopped")
		return
	}
	a.nextSeq++
	a.seen[cmd] = frame
	switch str(body["kind"]) {
	case "apply":
		d, c := str(body["decision"]), str(body["choice"])
		ids, ok := a.offered[d]
		switch {
		case !ok:
			a.ack(cmd, "rejected_invalid", "decision "+d+" was not offered")
		case a.applied[d] != "":
			a.ack(cmd, "duplicate", "decision "+d+" already applied with "+a.applied[d])
		case !ids[c]:
			a.ack(cmd, "rejected_invalid", c+" is not eligible for "+d)
		default:
			a.applied[d] = c
			a.permits[cmd] = [2]string{d, c}
			if a.open == d {
				a.open = ""
			}
			a.dispatch(cmd, d, c)
			a.offer()
		}
	case "stop":
		a.stopped = true
	}
}

func main() {
	broken := flag.String("broken", "", "double-dispatch | extra-settle (deliberately nonconforming)")
	flag.Parse()
	a := &adapter{broken: *broken, pc: map[string]int{}}
	in := bufio.NewReader(os.Stdin)
	out := bufio.NewWriter(os.Stdout)
	for {
		frame, err := readFrame(in)
		if err != nil {
			return
		}
		a.out = nil
		if len(frame) == 0 {
			a.offer()
		} else {
			a.handle(frame)
		}
		for _, b := range a.out {
			writeFrame(out, b)
		}
		writeFrame(out, nil)
		out.Flush()
	}
}
