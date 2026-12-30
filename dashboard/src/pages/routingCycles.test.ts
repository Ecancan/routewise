import { expect, test } from 'vitest'
import { laneRef, mergeCycles, returnFrom, branches, type Trace } from './routingCycles'
const first: Trace = {id:'a',session_ref:'s',turn_ref:'t',started:1,status:'complete',finished:2,requested:'auto',attempts:[],decisions:[],events:[{kind:'terminal',at:2,status:'complete'}]}
const tool: Trace = {...first,id:'b',started:3,status:'running',finished:null,cycle_kind:'tool',previous_request:'a',events:[{kind:'received',at:3}]}
test('live wins over overlapping pages in newest first order',()=>{
  expect(mergeCycles([first,{...tool,status:'complete'}],[tool])).toEqual([tool,first])
})
test('only an observed return within the turn closes a loop',()=>{
  for(const cycle_kind of ['tool','continuation'] as const) expect(returnFrom({...tool,cycle_kind},[first])).toBe(first)
  for(const patch of [{cycle_kind:'user'},{cycle_kind:'unknown'},{turn_ref:'other'},{session_ref:'other'},{started:1.5},{parent_request:'a'}] as const) expect(returnFrom({...tool,...patch},[first])).toBeUndefined()
})
test('without turn refs only the verified predecessor matches',()=>{
  const prior={...first,turn_ref:undefined}
  const unrelated={...prior,id:'other',started:1.2}
  const successor={...tool,turn_ref:undefined}
  expect(returnFrom(successor,[unrelated,prior])).toBe(prior)
  expect(returnFrom(successor,[unrelated])).toBeUndefined()
  expect(returnFrom({...successor,previous_request:undefined},[prior])).toBeUndefined()
})
test('both observed endpoints and a successful predecessor are required',()=>{
  expect(returnFrom({...tool,events:[]},[first])).toBeUndefined()
  for(const prior of [{...first,events:[]},{...first,status:'failed'},
    {...first,events:[{kind:'terminal',at:2,status:'error'}]}, {...first,parent_request:'x'}]) {
    expect(returnFrom(tool,[prior])).toBeUndefined()
  }
  expect(returnFrom({...tool,id:first.id},[first])).toBeUndefined()
})
test('siblings remain parallel under one parent',()=>{
 const children = ['x','y'].map(id=>({...tool,id,parent_request:'a'}))
 expect(branches([first,...children]).map(b=>[b.row.id,b.depth])).toEqual([['a',0],['x',1],['y',1]])
})
test('DAG child with an independent session joins its parent lane',()=>{
  const child={...tool,session_ref:'other',parent_request:'a'}
  expect(laneRef(child,new Map([[first.id,first]]))).toBe('s')
})
