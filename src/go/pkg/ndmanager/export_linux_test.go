// SPDX-License-Identifier: GPL-3.0-or-later

package ndmanager

import "time"

func (c *Client) SetAnswerTimeout(d time.Duration) { c.answerTimeout = d }
