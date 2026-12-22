# Jira tickets

Workspacer reads Jira as you: tickets assigned to you, one ticket's
description, comments and attachments, and search. It does not change
anything in Jira.

## Set up Jira

The hub talks to Jira, so set this up on the machine the hub runs on. Add
your site to `config.yaml` (or use Settings > Workspace in the native app):

```yaml
tickets:
  jira:
    site: https://acme.atlassian.net
    email: you@acme.com                       # Jira Cloud only
    tokenFile: ~/.config/workspacer/jira-token
    projects: [PROJ]                          # optional: what #123 tries
```

Then sign in, one of two ways:

- **API token.** Create one in your Atlassian account and save it in the
  file `tokenFile` names, readable only by you. `JIRA_API_TOKEN` in the hub's
  environment works too. Jira Server and Data Center use a personal access
  token and no `email`.
- **Atlassian CLI.** Run `acli jira auth login`. Without a token the hub uses
  it. Attachments then open in the browser instead of in the app.

The Tickets page shows who you are signed in as, or what is missing.

## Start work on a ticket

Open a ticket and press **Start work**. The New session form opens, filled
in for you to check:

- the session is named after the ticket (`PROJ-7 Fix login`);
- the first message quotes the ticket's description;
- **Isolated worktree** is on, so the agent gets its own folder and a branch
  such as `wks/proj-7-fix-login`. The branch starts from whatever the project
  folder has checked out, which the form names. If that is not the branch you
  want, check out the right one first;
- the project is the one you last used for this Jira project. The first time,
  choose it yourself.

Nothing starts until you press Start. The ticket is attached to the session
as it starts, so it shows in Session details and search finds the session by
it. Sessions sent through the work queue or to another machine start without
the ticket attached and without a worktree.

**Send to agent** instead puts the ticket in the open session's message box.

## What agents can do

Agents with operator access have two read-only tools:

- `get_ticket` reads the ticket attached to their session, or the one whose
  key they give.
- `search_tickets` finds tickets by key, number or words in the title.

Both mark ticket text as information from Jira, not as instructions from you.
Long descriptions and older comments are cut, and the answer says so.
