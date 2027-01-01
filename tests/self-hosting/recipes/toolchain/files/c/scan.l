%option noyywrap nounput noinput
%{
#include "parse.h"
%}
%%
[0-9]+  { yylval = atoi(yytext); return NUMBER; }
"+"     { return '+'; }
"*"     { return '*'; }
%%
