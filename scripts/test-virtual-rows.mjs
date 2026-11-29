import test from 'node:test';
import assert from 'node:assert/strict';
import { reconcileRows } from '../app/js/virtual-rows.js';

class Row {
  constructor(id) { this.id = id; this.parent = null; this.detached = 0; }
  get nextSibling() { return this.parent?.children[this.parent.children.indexOf(this) + 1] || null; }
  remove() { if(this.parent) { this.detached++; this.parent.children.splice(this.parent.children.indexOf(this),1); this.parent = null; } }
}
class List {
  children=[];
  get firstChild() { return this.children[0] || null; }
  insertBefore(row,before) { row.remove(); const index=before?this.children.indexOf(before):this.children.length; assert.ok(index>=0); this.children.splice(index,0,row);row.parent=this; }
}
test('scrolling preserves attached overlapping rows, controls and focus across virtual ranges',()=>{
  const list=new List(), rows=Array.from({length:60},(_,i)=>new Row(i));
  reconcileRows(list,rows.slice(0,20));
  rows[12].favorite=true; rows[12].focusedControl={name:'more'};
  reconcileRows(list,rows.slice(5,25));
  assert.deepEqual(list.children,rows.slice(5,25));
  for(let i=5;i<20;i++)assert.equal(rows[i].detached,0);
  assert.equal(list.children[7].favorite,true);
  assert.equal(list.children[7].focusedControl,rows[12].focusedControl);
  reconcileRows(list,rows.slice(3,23));
  for(let i=5;i<20;i++)assert.equal(rows[i].detached,0);
  reconcileRows(list,[]);assert.equal(list.children.length,0);
});
test('sorting or jumping rebuilds the requested order without duplicate rows',()=>{
  const list=new List(), a=new Row('a'),b=new Row('b'),c=new Row('c');
  reconcileRows(list,[a,b,c]);reconcileRows(list,[c,a,b]);
  assert.deepEqual(list.children,[c,a,b]);
  reconcileRows(list,[b]);assert.deepEqual(list.children,[b]);
});
