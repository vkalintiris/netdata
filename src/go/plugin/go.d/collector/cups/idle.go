// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import "time"

// systemd can start cupsd when the first client connects. Such a cupsd exits after IdleExitTimeout, 60 seconds by
// default, without a client, an active job, a shared printer and the web interface. A request in each cycle would keep it
// running for nothing, and a request while it sleeps would start it again.
//
// While cupsd sleeps, the last answer stays true: only cupsd changes its queues, and it does not exit with active jobs.
const (
	// quietTime is long enough for an idle cupsd to exit. After a change or a job, it first waits 30 seconds to write
	// its state, and IdleExitTimeout begins after that.
	quietTime = 100 * time.Second
	// stayTime is how long a cupsd that did not exit in the quiet time gets requests in each cycle.
	stayTime = time.Hour
)

// scheduler is a process of cupsd.
type scheduler struct {
	pid int
	// exitsWhenIdle is true if a service manager started it for a client.
	exitsWhenIdle bool
}

// idleServer decides whether the last answer of the server is enough.
type idleServer struct {
	// find returns the cupsd of this host, if it runs and is visible. lastPID makes that cheap.
	find func(lastPID int) (scheduler, bool)
	// isListening returns whether somebody accepts connections on the socket. It does not connect.
	isListening func(path string) bool

	pid        int  // The one that gave the last answer.
	canExit    bool // Whether it exits without work, and has none.
	answeredAt time.Time
	staysUntil time.Time

	socketPath string
	hadSocket  bool // Whether isListening knew the socket at the last answer.
}

// isBusy takes note of an answer with active jobs.
func (s *idleServer) isBusy() { s.canExit = false }

// answered takes note of an answer without active jobs. Service managers listen for cupsd on its socket, not on the
// network, so that socketPath is empty for a server that always runs.
func (s *idleServer) answered(now time.Time, socketPath string) {
	s.canExit = false
	if socketPath == "" {
		return
	}
	process, isFound := s.find(s.pid)
	if !isFound {
		return // It just gave an answer, so it is not visible: in another container, for example.
	}
	if process.pid != s.pid {
		s.pid = process.pid
		s.staysUntil = time.Time{}
	}
	s.canExit = process.exitsWhenIdle
	s.answeredAt = now
	s.socketPath = socketPath
	s.hadSocket = s.canExit && s.isListening(socketPath)
}

// answerHolds returns whether the server needs no request now.
func (s *idleServer) answerHolds(now time.Time) bool {
	if !s.canExit {
		return false
	}
	process, isFound := s.find(s.pid)
	switch {
	case !isFound:
		// It sleeps, unless somebody stopped its socket too. Then a request fails and does not start it.
		return !s.hadSocket || s.isListening(s.socketPath)
	case process.pid != s.pid:
		return false // It started for another client, which can have a job.
	case now.Before(s.staysUntil):
		return false
	case now.Sub(s.answeredAt) < quietTime:
		return true
	default:
		s.staysUntil = now.Add(stayTime)
		return false
	}
}
