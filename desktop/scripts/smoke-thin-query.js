// Run in an isolated loopback browser; creates a disposable fixture, never a signed-in space.
async () => {
 if((location.hostname !== '127.0.0.1' || location.protocol !== 'http:') || !navigator.serviceWorker.controller) throw Error('Isolated worker not ready');
 const call = async (path,body,method='POST') => {
   const r=await fetch(path,{method,headers:{'Content-Type': typeof body==='string'?'text/plain':'application/json'},body:typeof body==='string'?body:JSON.stringify(body)});
   const text=await r.text(); if(!r.ok) throw Error(`${r.status}: ${text.slice(0,1500)}`); return JSON.parse(text);
 };
 const space=await call('/api/repository/Thin%20query%20fixture',{branch:{main:{}}},'PUT');
 const endpoint='/api/repository/'+encodeURIComponent(space.subject)+'/branch/main/evaluate';
 const names=`(concept :person/name :the test.person/name :as text)
(concept :issue/title :the test.issue/title :as text)
(concept :issue/assignee :the test.issue/assignee :as entity)
(concept :issue/status :the test.issue/status :as text)
(concept :issue/body :the test.issue/body :as text)
`;
 const source=names+`(assert (id:jack :person/name "Jack Douglas"))
(assert (id:jill :person/name "Jill"))
(assert (id:a :issue/title "Assigned active" :issue/assignee id:jack :issue/status "In progress"
  :issue/body "${'x'.repeat(120000)}"))
(assert (id:b :issue/title "Assigned done" :issue/assignee id:jack :issue/status "Done" :issue/body "done"))
(assert (id:c :issue/title "Someone else" :issue/assignee id:jill :issue/status "In progress" :issue/body "other"))
`;
 await call(endpoint,source);
 const document=names+`(select {:issue ?issue :title ?title :body ?body}
  (?issue :issue/assignee ?person :issue/title ?title :issue/status "In progress" :issue/body ?body)
  (?person :person/name "Jack Douglas"))`;
 const response=await call(endpoint+'?transact=false',document);
 const assert = (ok, message) => { if (!ok) throw Error(message); };
 const read = async document => {
   const result = await call(endpoint+'?transact=false', document);
   assert(result.commits.claims === 0, 'Query committed claims');
   assert(JSON.stringify(result.revision_before) === JSON.stringify(result.revision_after), 'Query changed revision');
   return result;
 };
 assert(JSON.stringify(response).length > 100000, 'Fixture must exceed the old tool result limit');
 const texts = result => result.matches_after.at(-1).results.map(row => row.text);
 const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
 const person = texts(await read(names + '(select (?person :person/name "Jack Douglas"))'));
 assert(same(person, ['(id:jack :person/name "Jack Douglas")']), 'Person resolution mismatch');
 const query = names + '(select (?issue :issue/assignee id:jack :issue/title ?title :issue/status "In progress"))';
 const focused = await read(query);
 const rows = texts(focused);
 assert(rows.length === 1 && rows[0].includes('id:a '), 'Assigned active filter mismatch');
 assert(rows[0].includes('"Assigned active"') && !rows[0].includes(':issue/body'), 'Projection mismatch');
 assert(JSON.stringify(focused).length < 10000, 'Focused query response is too large');
 assert(texts(await read(query.replace('id:jack', 'id:nobody'))).length === 0, 'Unmatched exact identity must return zero');
 const noPerson = texts(await read(names + '(select (?person :person/name "Nobody"))'));
 assert(noPerson.length === 0, 'Missing person must stop issue lookup');
 return {passed: true, workerUnchanged: true, conceptResponseBytes: JSON.stringify(response).length,
   focusedResponseBytes: JSON.stringify(focused).length, matched: rows,
   emptyIdentityMatches: 0, commits: 0, query};
}
