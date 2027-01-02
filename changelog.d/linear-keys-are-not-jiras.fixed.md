- With Jira set up, a ticket key from Linear such as `ENG-12` no longer becomes a
  link to a Jira page that does not exist. Workspacer asks Jira for a key whose
  project is not in `tickets.jira.projects`, and adds no link if Jira cannot say.
