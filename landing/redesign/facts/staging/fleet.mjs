// Every state of the chat transcript, as conversations a scripted hub serves
// (hub.mjs) to the native app and the phone page alike. Paths, names and
// numbers are made up.
//
// A state: { id, group, title, items, row?, reactions?, reply?, stream?, only?,
// native?, phone? }. `items` are `sessions.conversation` items; `row` is laid
// over the session's row; `reply` is what a send gets ("hold" never answers,
// "fail" refuses); `native`/`phone` are capture steps and options (native.py,
// phone.mjs), or `false` to leave that client out.

const CWD = '/home/dev/acme/uploader';
let clock = 0;
/** Items spaced along a day: `at(minutesAgo)` moves the clock, each item adds `step` seconds. */
const talk = (minutesAgo, ...items) => {
  clock = -minutesAgo * 60;
  return items.flat(Infinity).map((it) => {
    const { after = 6, ...item } = it;
    clock += after;
    return { ...item, ago: -clock };
  });
};
let n = 0;
const you = (text, more = {}) => ({ kind: 'user_message', text, message_id: `u${++n}`, ...more });
const says = (text, more = {}) => ({ kind: 'assistant_text', text, message_id: `m${++n}`, ...more });
const call = (name, input, content = 'ok', more = {}) => {
  const id = `t${++n}`;
  const { decision, running, after = 3, took = 4, ...use } = more;
  return [
    { kind: 'tool_use', id, name, input, after, ...use },
    ...(decision ? [{ kind: 'decision', tool_use_id: id, tool: name, after: 1, ...decision }] : []),
    ...(running ? [] : [{ kind: 'tool_result', tool_use_id: id, content, after: took, ...(more.is_error || (decision && decision.outcome === 'denied') ? { is_error: true } : {}) }]),
  ];
};
const think = (text, after = 2) => ({ kind: 'reasoning', item_id: `r${++n}`, text, after });
const uuid = (i) => `6f1c2e1a-0b5e-4bd8-9f7e-2d6a8a1b9c${(10 + i).toString(16)}`;


const U='/home/dev/acme/uploader', W='/home/dev/acme/web', D='/home/dev/acme/docs';
const working = { mode: 'responding', ambientState: 'streaming' };
const cl='sonnet', cs='sonnet', cx='gpt-5.6-codex';
const bash=(command,out='ok',m)=>call('Bash',{command},out,m);
const edit=()=>call('Edit',{file_path:`${U}/src/queue.rs`,old_string:'    self.next = 0;',new_string:'    // Carry on after the last finished chunk.\n    self.next = self.finished + 1;\n    self.wake.notify_one();'},'Updated.');
const test=()=>call('Write',{file_path:`${U}/tests/sleep.rs`,content:'#[test]\nfn carries_on_after_a_sleep() {\n    let queue = Queue::half_done();\n    queue.sleep();\n    queue.wake();\n    assert_eq!(queue.next(), 4);\n}\n'},'Written.');
const FLEET='[fleet] Worker finished:\n- Review the upload queue (session:s-review, cwd /home/dev/acme/uploader) — last reply: One thing to fix: a second wake can send chunk 4 twice. The rest holds.\n\nReview each result.';
export const STATES = [
 { id:'s-upload', title:'Fix uploads after sleep', row:{cwd:U,model:cl,mode:'approval',ambientState:'waiting_approval',pendingRequestId:'a1',pendingApproval:{toolName:'Bash',toolInput:{command:'cargo test --workspace',description:'Run the full suite'}}},
   items: talk(14, you('Uploads stop when my laptop sleeps. Find out why, fix it, and get Codex to review the fix.'),
     says('I will read the queue first.'), call('Grep',{pattern:'resume_chunk',path:'src'},'src/queue.rs:88'), call('Read',{file_path:`${U}/src/queue.rs`},'88 fn resume_chunk'), edit(), test(), bash('cargo test --test sleep','test result: ok. 1 passed',{took:48}),
     says('Found it. The queue set its place back to zero on every wake, so the server refused the repeat and the upload waited forever. It now carries on from the last finished chunk, and a new test puts it through a sleep.\n\nCodex is reviewing the change.'),
     call('mcp__workspacer__spawn_agent',{message:'Review src/queue.rs and tests/sleep.rs. Report anything that can lose or repeat a chunk. Do not edit files.',label:'Review the upload queue',provider:'codex'},'{"sessionId":"s-review","messageQueued":true}'),
     you(FLEET,{after:240}), edit(), says('Good catch from Codex: two wakes in a row could send the same chunk twice. That is fixed too. I want to run the full suite before I commit.')) },
 { id:'s-review', title:'Review the upload queue', row:{parentSessionId:'s-upload',provider:'codex',model:cx,cwd:U}, items: talk(8, you('Review src/queue.rs and tests/sleep.rs. Report anything that can lose or repeat a chunk. Do not edit files.'), says('One thing to fix: a second wake can send chunk 4 twice. The rest holds.')) },
 { id:'s-windows', title:'Check it on Windows', row:{parentSessionId:'s-upload',provider:'codex',model:cx,cwd:U,...working}, items: talk(3, you('Check the wake path on Windows.'), says('Reading the power events.')) },
 { id:'s-billing', title:'Billing export to CSV', row:{cwd:W,provider:'codex',model:cx,mode:'question',ambientState:'waiting_question',pendingRequestId:'q1',pendingQuestions:[{header:'Refunds',question:'How should refunds show in the export?',multiSelect:false,options:[{label:'Their own row',description:'One row per refund, with a minus amount.'},{label:'A column on the invoice',description:'One row per invoice, refunds beside it.'}]}]},
   items: talk(26, you('Add a CSV export to the billing page. Finance needs it for the monthly close.'), says('The export works for invoices. One thing decides the rest.')) },
 { id:'s-dark', title:'Dark mode for settings', row:{cwd:W,model:cs,...working}, items: talk(5, you('The settings page ignores dark mode. Fix it.'), says('Three colours are written in by hand. Moving them to the theme.'), call('Read',{file_path:`${W}/src/settings.css`})) },
 { id:'s-docs', title:'Write the upload guide', row:{cwd:D,provider:'codex',model:cx,...working}, items: talk(9, you('Write a short guide to resumable uploads.'), says('Drafting it from the tests.')) },
 { id:'s-search', title:'Faster search on long lists', row:{cwd:W,model:cl}, items: talk(95, you('Search is slow past 5,000 rows. Make it fast and open a pull request.'), says('Search now keeps an index and answers in 9 ms on 20,000 rows. The pull request is open.'),
   you('[pull request] Updates on acme/web #48 https://github.com/acme/web/pull/48 (2 new):\n\n- CI failed on 4f2a9c1d: 1 of 5 checks (event ci-failed)\n  > CI / build (windows) https://github.com/acme/web/actions/runs/1/job/2\n\n- src/search.ts:88 (thread T1)\n  sam:\n  > Can this skip rows that are hidden?\n\nLook into the failed checks.',{after:900}),
   call('Read',{file_path:`${W}/src/search.ts`}), call('Edit',{file_path:`${W}/src/search.ts`,old_string:'for (const row of rows) add(row);',new_string:'for (const row of rows) {\n  if (row.hidden) continue;\n  add(row);\n}'},'Updated.'), call('Bash',{command:'npm test'},'ok',{took:40}),
   says('Both are done. The Windows build failed on a path with a backslash, and hidden rows are skipped now. I pushed the fix and answered Sam in the thread.')) },
 { id:'s-deps', title:'Update dependencies', row:{cwd:U,model:cs}, items: talk(200, you('Update what is safe to update.'), says('Eleven updated, two held back. The notes say why.')) },
 { id:'juno', title:'Juno', row:{lookout:true,label:'Juno',model:cs,cwd:'/home/dev'}, reactions:[{message_id:'j3',by:'agent',emoji:'👍'}],
   items: talk(30, you('How is the upload fix going?',{message_id:'j1'}), says('It works, and Codex reviewed it. It wants to run the full test suite, so there is an approval waiting for you.',{message_id:'j2'}), you('Great. Nudge me when it is ready to merge',{message_id:'j3',after:200}), call('mcp__workspacer__react',{},'{"ok":true}'), you('What else needs me?',{message_id:'j4',after:300}), says('One thing: **Billing export to CSV** asks how refunds should show.\n\nThree agents are still working. Nothing is stuck.',{message_id:'j5'})) },
];
export const stamped = (items, now) => items.map(({ ago, ...item }) => ({ ...item, timestamp: new Date(now - ago * 1000).toISOString() }));
