// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"errors"
	"time"
)

// systemd can start cupsd when the first client connects. Such a cupsd exits after IdleExitTimeout, 60 seconds by
// default, without a client, an active job, a shared printer and the web interface. A request in each cycle would keep it
// running for nothing, and a request while it sleeps would start it again.
//
// While cupsd sleeps, the last answer stays true: only cupsd changes its queues, and it does not exit with active jobs.
// That is not so if somebody stopped it, or if it crashed.
const (
	// quietTime is long enough for an idle cupsd to exit. After a change or a job, it first waits 30 seconds to write
	// its state, and IdleExitTimeout begins after that.
	quietTime = 100 * time.Second
	// stayTime is how long a cupsd that did not exit in the quiet time gets requests in each cycle.
	stayTime = time.Hour
	// earliestExit is a little less than IdleExitTimeout. A cupsd that ends sooner after a request did not exit by itself.
	earliestExit = 55 * time.Second
)

var errSchedulerEnded = errors.New("cupsd was stopped or crashed, and its socket still starts it. " +
	"Netdata waits until another program starts it")

// scheduler is a process of cupsd.
type scheduler struct {
	pid int
	// exitsWhenIdle is true if a service manager started it for a client.
	exitsWhenIdle bool
}

// nextStep is what a cycle has to do.
type nextStep int

const (
	askNow     nextStep = iota
	holdAnswer          // The last answer is still true, or not older than quietTime.
	reportEnd           // There is no answer, and a request would start what somebody stopped.
)

// idleServer decides whether the server needs a request.
type idleServer struct {
	// find returns the cupsd processes of this host that are visible. lastPID makes that cheap.
	find func(lastPID int) []scheduler
	// isListening returns whether somebody accepts connections on the socket. It does not connect.
	isListening func(path string) bool

	// The cupsd that gave the last answer. Without onDemand, nothing is known about it, and it gets a request each time.
	pid        int
	onDemand   bool
	socketPath string
	isBusy     bool
	answeredAt time.Time
	staysUntil time.Time

	afterEnd nextStep // What follows from its end, or askNow while it runs.
}

// answered takes note of an answer. socketPath is empty if the server is not that of a default socket, so that a cupsd
// process of this host says nothing about it.
func (s *idleServer) answered(now time.Time, socketPath string, isBusy bool) {
	s.onDemand = false
	s.afterEnd = askNow
	if socketPath == "" {
		return
	}
	found := s.find(s.pid)
	if len(found) != 1 {
		return // It just gave an answer, so it is not visible, or it is not clear which one gave it.
	}
	if found[0].pid != s.pid {
		s.pid = found[0].pid
		s.staysUntil = time.Time{}
	}
	s.onDemand = found[0].exitsWhenIdle && s.isListening(socketPath)
	s.socketPath = socketPath
	s.isBusy = isBusy
	s.answeredAt = now
}

func (s *idleServer) next(now time.Time) nextStep {
	if !s.onDemand {
		return askNow
	}
	found := s.find(s.pid)
	if len(found) == 0 {
		if !s.isListening(s.socketPath) {
			return askNow // The request fails and does not start it.
		}
		if s.afterEnd == askNow {
			s.afterEnd = reportEnd
			if !s.isBusy && now.Sub(s.answeredAt) >= earliestExit {
				s.afterEnd = holdAnswer
			}
		}
		return s.afterEnd
	}

	isSame := len(found) == 1 && found[0].pid == s.pid && s.afterEnd == askNow
	switch {
	case !isSame:
		return askNow // Another client started it and can have a job.
	case s.isBusy, now.Before(s.staysUntil):
		return askNow
	case now.Sub(s.answeredAt) < quietTime:
		return holdAnswer
	default:
		s.staysUntil = now.Add(stayTime)
		return askNow
	}
}
