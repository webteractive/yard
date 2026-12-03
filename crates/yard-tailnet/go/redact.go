package main

import (
	"fmt"
	"os"
	"regexp"
)

// A sign-in link enrolls the device into whichever account opens it, so none reaches a log
// (sharing spec §2): every link on Tailscale's login host is replaced, whatever its scheme,
// case or path, and so is any link with a control server's /a/ sign-in path.
var loginLink = regexp.MustCompile(`(?i)https?://(login\.tailscale\.com/|[^\s"'<>/]+/a/)[^\s"'<>]*`)

func redact(line string) string {
	return loginLink.ReplaceAllString(line, "<login link>")
}

// logf is tsnet's Logf and UserLogf: one redacted line on stderr, which is the unit's log.
func logf(format string, args ...any) {
	line := redact(fmt.Sprintf(format, args...))
	if len(line) == 0 || line[len(line)-1] != '\n' {
		line += "\n"
	}
	os.Stderr.WriteString("tsnet: " + line)
}
