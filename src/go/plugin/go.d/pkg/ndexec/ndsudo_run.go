// SPDX-License-Identifier: GPL-3.0-or-later

package ndexec

import (
	"bytes"
	"context"
	"errors"
	"io"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"

	"github.com/netdata/netdata/go/plugins/logger"
)

// ErrPreviousRunNotExited reports that an earlier RunNDSudo or RunManaged call with the same command and arguments
// timed out and its command has not exited yet, or that nd-manager has not said yet what became of an earlier start of
// it. No further instance is started meanwhile.
var ErrPreviousRunNotExited = errors.New("a previous run that timed out has not exited")

// ndsudoExitWait bounds two waits of a privileged run: for the command to exit after the timeout or a failed start, and
// for its output to end after it exits, as for the other Run helpers.
const ndsudoExitWait = commandWaitDelay

// ndsudoUnreaped counts, per command line, the privileged commands that nobody waits for any more and that are still
// running, so a command that hangs on every call does not accumulate root processes.
var ndsudoUnreaped = struct {
	mu   sync.Mutex
	runs map[string]int
}{
	runs: make(map[string]int),
}

func commandKey(path string, argv []string) string {
	return strings.Join(append([]string{path}, argv...), "\x00")
}

func hasUnreaped(key string) bool {
	ndsudoUnreaped.mu.Lock()
	defer ndsudoUnreaped.mu.Unlock()
	return ndsudoUnreaped.runs[key] > 0
}

// giveUp makes hasUnreaped report a command until exited is closed. The returned function waits for that, but at most
// ndsudoExitWait.
func giveUp(key string, exited <-chan struct{}) (awaitExit func()) {
	ndsudoUnreaped.mu.Lock()
	ndsudoUnreaped.runs[key]++
	ndsudoUnreaped.mu.Unlock()
	released := make(chan struct{})
	go func() {
		<-exited
		ndsudoUnreaped.mu.Lock()
		if ndsudoUnreaped.runs[key]--; ndsudoUnreaped.runs[key] == 0 {
			delete(ndsudoUnreaped.runs, key)
		}
		ndsudoUnreaped.mu.Unlock()
		close(released)
	}()
	return func() {
		select {
		case <-released:
		case <-time.After(ndsudoExitWait):
		}
	}
}

func runNDSudo(log *logger.Logger, timeout time.Duration, argv []string) ([]byte, string, error) {
	return runPrivileged(context.Background(), log, timeout, "RunNDSudo", defaultRunner.ndSudoPath, argv,
		func(ctx context.Context, opts ProcessOptions) (*Process, error) {
			return startNDSudoProcess(ctx, opts, argv)
		})
}

// runPrivileged collects the output of a command this process may be unable to signal. path is what the command is
// called in errors, in the log, and when telling runs of the same command apart.
func runPrivileged(
	ctx context.Context,
	log *logger.Logger,
	timeout time.Duration,
	label, path string,
	argv []string,
	start func(context.Context, ProcessOptions) (*Process, error),
) ([]byte, string, error) {
	cmdStr := strings.Join(append([]string{path}, argv...), " ")
	if log != nil {
		log.Debugf("executing: %s", cmdStr)
	}
	key := commandKey(path, argv)
	if hasUnreaped(key) {
		return nil, cmdStr, runError(label, cmdStr, ErrPreviousRunNotExited, nil)
	}

	if ctx == nil {
		ctx = context.Background()
	}
	if timeout > 0 {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, timeout)
		defer cancel()
	}
	stdout, stderr, err := newCaptures()
	if err != nil {
		return nil, cmdStr, runError(label, cmdStr, err, nil)
	}
	// Canceling ctx at the timeout terminates the command where the caller may signal it.
	p, err := start(ctx, ProcessOptions{
		Stdout: stdout.w,
		Stderr: stderr.w,
	})
	stdout.startCopy()
	stderr.startCopy()
	if err != nil {
		stdout.close()
		stderr.close()
		if errors.Is(err, context.Canceled) {
			err = contextError(ctx)
		}
		return nil, cmdStr, runError(label, cmdStr, err, nil)
	}
	var waitErr error
	exited := make(chan struct{})
	go func() {
		waitErr = p.Wait()
		close(exited)
	}()

	select {
	case <-exited:
		// A descendant can hold the output open after the command exits.
		if !endOutput(ndsudoExitWait, stdout, stderr) && waitErr == nil {
			waitErr = exec.ErrWaitDelay
		}
	case <-ctx.Done():
		// From the timeout until the command exits, runs of the same command line are refused.
		awaitExit := giveUp(key, exited)
		// A writer that cannot be signaled dies of SIGPIPE at its next write, unless it handles SIGPIPE or EPIPE
		// itself. The output is cut here, so the run reports the timeout even if the command exits during the wait.
		stdout.close()
		stderr.close()
		awaitExit()
		return stdout.buf.Bytes(), cmdStr, runError(label, cmdStr, contextError(ctx), stderr.buf.Bytes())
	}
	if waitErr != nil {
		if ctx.Err() != nil {
			waitErr = contextError(ctx)
		}
		return stdout.buf.Bytes(), cmdStr, runError(label, cmdStr, waitErr, stderr.buf.Bytes())
	}
	return stdout.buf.Bytes(), cmdStr, nil
}

// capture collects what a command writes to one pipe.
type capture struct {
	r, w *os.File
	buf  bytes.Buffer
	done chan struct{}
	once sync.Once
}

func newCaptures() (*capture, *capture, error) {
	stdout, err := newCapture()
	if err != nil {
		return nil, nil, err
	}
	stderr, err := newCapture()
	if err != nil {
		_ = stdout.r.Close()
		_ = stdout.w.Close()
		return nil, nil, err
	}
	return stdout, stderr, nil
}

func newCapture() (*capture, error) {
	r, w, err := os.Pipe()
	if err != nil {
		return nil, err
	}
	return &capture{
		r:    r,
		w:    w,
		done: make(chan struct{}),
	}, nil
}

// startCopy closes the caller's copy of the write end, which the started command now holds, and collects the output.
func (c *capture) startCopy() {
	_ = c.w.Close()
	go func() {
		defer close(c.done)
		_, _ = io.Copy(&c.buf, c.r)
	}()
}

// close closes the read end, ending the copy, and waits for the copy. It is idempotent.
func (c *capture) close() {
	c.once.Do(func() { _ = c.r.Close() })
	<-c.done
}

// endOutput waits up to wait for the copies to reach the end of the output, then closes them. It reports whether the
// output ended by itself.
func endOutput(wait time.Duration, captures ...*capture) bool {
	timer := time.NewTimer(wait)
	defer timer.Stop()
	ended := true
	for _, c := range captures {
		select {
		case <-c.done:
		case <-timer.C:
			ended = false
		}
		if !ended {
			break
		}
	}
	for _, c := range captures {
		c.close()
	}
	return ended
}
