// b2fclient is a Winlink client (wl2k-go's fbb package, as Pat uses) for
// testing the post office over TCP: it optionally queues one message, runs
// one B2F exchange as `-call`, then prints the subjects of the messages in
// its inbox, one per line, prefixed "INBOX ".
package main

import (
	"flag"
	"fmt"
	"log"
	"net"
	"os"
	"strings"

	"github.com/la5nta/wl2k-go/fbb"
	"github.com/la5nta/wl2k-go/mailbox"
)

func main() {
	call := flag.String("call", "", "our callsign")
	target := flag.String("target", "", "gateway callsign")
	addr := flag.String("addr", "", "host:port of the post office")
	mbox := flag.String("mbox", "", "mailbox directory")
	to := flag.String("to", "", "queue a message to these addresses (comma separated)")
	subject := flag.String("subject", "test", "subject of the queued message")
	body := flag.String("body", "Hello from the test.", "body of the queued message")
	fw := flag.String("fw", "", "also ask for mail for these accounts (comma separated)")
	flag.Parse()

	h := mailbox.NewDirHandler(*mbox, false)
	if err := h.Prepare(); err != nil {
		log.Fatal(err)
	}
	if *to != "" {
		msg := fbb.NewMessage(fbb.Private, *call)
		msg.SetFrom(*call)
		for _, a := range strings.Split(*to, ",") {
			msg.AddTo(a)
		}
		msg.SetSubject(*subject)
		msg.SetBody(*body)
		if err := h.AddOut(msg); err != nil {
			log.Fatal(err)
		}
	}
	conn, err := net.Dial("tcp", *addr)
	if err != nil {
		log.Fatal(err)
	}
	s := fbb.NewSession(*call, *target, "CN87", h)
	if *fw != "" {
		for _, a := range strings.Split(*fw, ",") {
			s.AddAuxiliaryAddress(fbb.AddressFromString(a))
		}
	}
	stats, err := s.Exchange(conn)
	if err != nil {
		fmt.Fprintln(os.Stderr, "exchange:", err)
		os.Exit(1)
	}
	fmt.Printf("SENT %d RECEIVED %d\n", len(stats.Sent), len(stats.Received))
	in, _ := h.Inbox()
	for _, m := range in {
		b, _ := m.Body()
		fmt.Printf("INBOX %s | %s | %s\n", m.From(), m.Subject(), strings.TrimSpace(b))
	}
}
