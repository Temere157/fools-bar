# Reminders

How an agent comes back to something later, at a time it chooses, without anyone writing to it.

An agent only replies when someone writes, so without reminders an agent that wants to check on a build in twenty minutes, or pick a task up at nine tomorrow, can only wait for it in a command.
Waiting that way holds the session's [slot](sessions.md#sharing-a-providers-slots) for as long as it sleeps, is cut off after the command's timeout, and is lost if the server stops.
So an agent sets a reminder with a tool, ends its reply, and the server writes to it when the reminder is due.

## Two tools

An agent sets a reminder either for a date and time, with `remind_at`, or for a while from now, with `remind_in`.
The two are kept apart, rather than one tool taking either, so each has one required argument with one meaning, and a model can't give both or neither.

`remind_at` takes an RFC 3339 time with an offset, or a local time naming a time zone in RFC 9557's brackets.
The user speaks in their own time zone, and a model working out an offset by hand gets daylight saving wrong, so naming the zone leaves that to the server's time zone database, the system's own, kept up to date with the system rather than with the server.
The zone can be an IANA name, or `user` for the user's: the zone of their latest message in the session, as their client [recorded](participants.md#handing-messages-to-a-model) it, or else the latest the server has seen from them anywhere.
Writing `[user]` where a zone's name goes, rather than a separate argument, keeps one argument saying when, and keeps the user's zone explicit: a time with neither offset nor zone is refused rather than taken as any zone in particular.
The user's zone is worked out when the reminder is set, so a reminder for nine in the morning stays at the moment it was set for if the user travels afterwards.
Where the server doesn't know it yet, the call fails, telling the agent to ask the user.
A machine without a time zone database, such as a minimal container, can't read named zones at all, so there only times with offsets work, and messages are tagged without their local time.

`remind_in` takes a duration such as `1h30m` or `2 days`, counted in UTC, where every day is 24 hours.

Either way, the reminder keeps the zone it was given in, or else the user's, and says when it's due in that zone's local time as well as in UTC, both when it's set and when it arrives, so the agent can tell the user when in their own terms.

Each reminder carries a note, the agent's own words to itself, since by the time it arrives the agent may have moved on, and the note has to say what to do on its own.

## Delivering them

A reminder is kept in the session's document, named by the id of the call that set it, so a call run again after a crash finds it rather than setting a second one, and one that falls due while the server is down is delivered as soon as it starts.

Once it's due, the server posts a notice from the scheduler, addressed to the agent that set it, saying when it was set and for when, followed by the note.
It's a notice that asks for a reply, unlike those that only inform, since starting the agent again is its whole point.
It's posted in the same change that records the reminder as delivered, so it's never delivered twice.
A reminder that falls due while the agent is busy is delivered once it's done, after its reply, as a message from anyone would be.

A session the user has archived holds its reminders until it's brought back, when any that fell due meanwhile are delivered, as it answers nothing while archived.
A stopped session still has its reminders delivered, where the user can see them, but the agent doesn't reply until the user writes, as with any other message.

A reminder is addressed to the agent that set it, so in a session whose replying agent has since changed it's delivered to an agent that won't answer it, as any message addressed to that agent would be.

The server looks at the clock at least once a minute while a reminder is waiting, so one still falls due on time, within a minute, after the clock is changed or the machine wakes from sleep.

## Still to do

- Cancelling a reminder, and the agent listing the ones it has set, once agents find they set reminders they no longer want.
- Clients showing a session's waiting reminders, such as in its sidebar entry, so the user can see that an idle session will wake.
- Repeating reminders, such as every morning, which would want a rule for what happens to occurrences missed while the server was down.
